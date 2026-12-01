"""T03-SERIAL-A 受控命名管道服务端（票 A 无 COM 门禁工装，不是票 B 的 VSPD 证据）。

用途：本工具链的 Rust `std` 没有 `os::windows::named_pipe`，`CreateNamedPipeW` 又在
windows-sys 的 `Win32_System_Pipes` feature 下——超出本票允许的 feature 集合。
Rust 客户端侧用已允许集合内的 `CreateFileW(..., FILE_FLAG_OVERLAPPED)` 打开真实命名管道；
管道实例由本子进程用 ctypes 直接调用 Win32 API 创建，符合计划「假打开器/命名管道受控子进程」。

用法：
    python t03_pipe_server.py <pipe_path> <output_capacity> <input_capacity>
启动后在 127.0.0.1 临时端口绑定控制 socket，stdout 打印 `READY <port>` 并 flush。

控制协议（每行 UTF-8，应答一行）：
    SEND <hex>  把 hex 字节异步写入管道（应答 QUEUED）
    POLL        返回自上次 POLL 以来从管道读到的全部字节 hex（应答 HEX <hex>）
    GATE        挂起服务端读线程的 ReadFile（客户端→服务端缓冲因此填满；应答 OK）
    UNGATE      恢复服务端读线程（应答 OK）
    PING        应答 PONG
    EXIT        停线程、关句柄、退出（应答 BYE）

管道为 PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED 的字节型单实例管道；读写各自线程、
各自 OVERLAPPED 事件，客户端断开后自动 DisconnectNamedPipe + 重 Connect，供重开用例。
"""

import ctypes
import ctypes.wintypes as wt
import queue
import socket
import sys
import threading

k32 = ctypes.windll.kernel32

PIPE_ACCESS_DUPLEX = 0x00000003
FILE_FLAG_OVERLAPPED = 0x40000000
PIPE_TYPE_BYTE = 0x00000000
PIPE_READMODE_BYTE = 0x00000000
PIPE_WAIT = 0x00000000
PIPE_REJECT_REMOTE_CLIENTS = 0x00000008
INVALID_HANDLE_VALUE = wt.HANDLE(-1).value
ERROR_IO_PENDING = 997
ERROR_INSUFFICIENT_BUFFER = 122
ERROR_PIPE_CONNECTED = 535
ERROR_SEM_TIMEOUT = 121
ERROR_BROKEN_PIPE = 109
ERROR_OPERATION_ABORTED = 995
ERROR_PIPE_NOT_CONNECTED = 233
ERROR_NO_DATA = 232
INFINITE = 0xFFFFFFFF


class OVERLAPPED(ctypes.Structure):
    _fields_ = [
        ("Internal", ctypes.c_void_p),
        ("InternalHigh", ctypes.c_void_p),
        ("Offset", wt.DWORD),
        ("OffsetHigh", wt.DWORD),
        ("hEvent", wt.HANDLE),
    ]


CreateNamedPipeW = k32.CreateNamedPipeW
CreateNamedPipeW.restype = wt.HANDLE
CreateNamedPipeW.argtypes = [
    wt.LPCWSTR, wt.DWORD, wt.DWORD, wt.DWORD,
    wt.DWORD, wt.DWORD, wt.DWORD, ctypes.c_void_p,
]
ConnectNamedPipe = k32.ConnectNamedPipe
ConnectNamedPipe.restype = wt.BOOL
ConnectNamedPipe.argtypes = [wt.HANDLE, ctypes.POINTER(OVERLAPPED)]
DisconnectNamedPipe = k32.DisconnectNamedPipe
DisconnectNamedPipe.restype = wt.BOOL
DisconnectNamedPipe.argtypes = [wt.HANDLE]
ReadFile = k32.ReadFile
ReadFile.restype = wt.BOOL
ReadFile.argtypes = [
    wt.HANDLE, ctypes.c_void_p, wt.DWORD,
    ctypes.POINTER(wt.DWORD), ctypes.POINTER(OVERLAPPED),
]
WriteFile = k32.WriteFile
WriteFile.restype = wt.BOOL
WriteFile.argtypes = [
    wt.HANDLE, ctypes.c_void_p, wt.DWORD,
    ctypes.POINTER(wt.DWORD), ctypes.POINTER(OVERLAPPED),
]
CreateEventW = k32.CreateEventW
CreateEventW.restype = wt.HANDLE
CreateEventW.argtypes = [ctypes.c_void_p, wt.BOOL, wt.BOOL, wt.LPCWSTR]
WaitForSingleObject = k32.WaitForSingleObject
WaitForSingleObject.restype = wt.DWORD
WaitForSingleObject.argtypes = [wt.HANDLE, wt.DWORD]
GetOverlappedResult = k32.GetOverlappedResult
GetOverlappedResult.restype = wt.BOOL
GetOverlappedResult.argtypes = [
    wt.HANDLE, ctypes.POINTER(OVERLAPPED),
    ctypes.POINTER(wt.DWORD), wt.BOOL,
]
CloseHandle = k32.CloseHandle
CloseHandle.restype = wt.BOOL
CloseHandle.argtypes = [wt.HANDLE]
GetLastError = k32.GetLastError
GetLastError.restype = wt.DWORD


def new_overlapped():
    ov = OVERLAPPED()
    ov.Offset = 0
    ov.OffsetHigh = 0
    ov.hEvent = CreateEventW(None, False, False, None)
    return ov


def wait_done(handle, ov):
    """等待本次重叠操作终结并返回 (ok, n, last_error)。"""
    WaitForSingleObject(ov.hEvent, INFINITE)
    n = wt.DWORD(0)
    ok = GetOverlappedResult(handle, ctypes.byref(ov), ctypes.byref(n), False)
    return bool(ok), n.value, GetLastError()


class PipeServer:
    def __init__(self, name, out_cap, in_cap):
        self.name = name
        self.handle = CreateNamedPipeW(
            name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, out_cap, in_cap, 0, None,
        )
        if self.handle is None or self.handle == INVALID_HANDLE_VALUE:
            raise OSError(f"CreateNamedPipeW 失败 err={GetLastError()}")
        self.connected = threading.Event()
        self.stop = threading.Event()
        # reader_gate：置位=放行读；清除=挂起（客户端写出会因输入缓冲满而真正挂起）。
        self.reader_gate = threading.Event()
        self.reader_gate.set()
        self.collected = bytearray()
        self.lock = threading.Lock()
        self.send_q = queue.Queue()

    def accept(self):
        """重叠等待一次客户端连接。True 表示已连接。"""
        while not self.stop.is_set():
            ov = new_overlapped()
            ok = ConnectNamedPipe(self.handle, ctypes.byref(ov))
            err = GetLastError()
            if not ok:
                if err == ERROR_IO_PENDING:
                    done, _, err2 = wait_done(self.handle, ov)
                    if not done and err2 not in (ERROR_PIPE_NOT_CONNECTED,):
                        CloseHandle(ov.hEvent)
                        continue
                elif err == ERROR_PIPE_CONNECTED:
                    pass
                else:
                    CloseHandle(ov.hEvent)
                    self.disconnect()
                    continue
            CloseHandle(ov.hEvent)
            self.connected.set()
            return True
        return False

    def disconnect(self):
        self.connected.clear()
        DisconnectNamedPipe(self.handle)

    def reader_loop(self):
        buf = ctypes.create_string_buffer(65536)
        while not self.stop.is_set():
            if not self.reader_gate.wait(0.2):
                continue
            if not self.connected.wait(0.2):
                continue
            if not self.reader_gate.is_set():
                continue
            ov = new_overlapped()
            n = wt.DWORD(0)
            ok = ReadFile(self.handle, buf, 65536, ctypes.byref(n), ctypes.byref(ov))
            err = GetLastError()
            if not ok:
                if err == ERROR_IO_PENDING:
                    done, got, err2 = wait_done(self.handle, ov)
                    CloseHandle(ov.hEvent)
                    if not done:
                        if err2 in (ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_OPERATION_ABORTED, ERROR_NO_DATA):
                            self.disconnect()
                        continue
                    n = wt.DWORD(got)
                else:
                    CloseHandle(ov.hEvent)
                    if err in (ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA):
                        self.disconnect()
                    continue
            count = n.value
            if count > 0:
                with self.lock:
                    self.collected.extend(buf.raw[:count])
            else:
                self.disconnect()
            if self.stop.is_set():
                break
            # 继续等待新连接（由 connector 线程负责 reconnect）。
            self.connected.clear() if count == 0 else None

    def connector_loop(self):
        while not self.stop.is_set():
            if self.connected.is_set():
                self.stop.wait(0.05)
                continue
            self.accept()

    def writer_loop(self):
        while not self.stop.is_set():
            try:
                chunk = self.send_q.get(timeout=0.2)
            except queue.Empty:
                continue
            if chunk is None:
                break
            while not self.stop.is_set():
                if not self.connected.wait(0.2):
                    continue
                mv = (ctypes.c_char * len(chunk)).from_buffer_copy(chunk)
                ov = new_overlapped()
                n = wt.DWORD(0)
                ok = WriteFile(self.handle, mv, len(chunk), ctypes.byref(n), ctypes.byref(ov))
                err = GetLastError()
                if not ok and err == ERROR_IO_PENDING:
                    done, got, err2 = wait_done(self.handle, ov)
                    CloseHandle(ov.hEvent)
                    if done:
                        break
                    if err2 in (ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_OPERATION_ABORTED, ERROR_NO_DATA):
                        self.disconnect()
                        continue
                    break
                CloseHandle(ov.hEvent)
                if ok:
                    break
                self.disconnect()

    def take_collected(self):
        with self.lock:
            out = bytes(self.collected)
            self.collected.clear()
            return out

    def shutdown(self):
        self.stop.set()
        try:
            self.send_q.put(None)
        except Exception:
            pass
        DisconnectNamedPipe(self.handle)
        CloseHandle(self.handle)


def serve(name, out_cap, in_cap):
    server = PipeServer(name, out_cap, in_cap)
    threads = [
        threading.Thread(target=server.reader_loop, daemon=True),
        threading.Thread(target=server.connector_loop, daemon=True),
        threading.Thread(target=server.writer_loop, daemon=True),
    ]
    for t in threads:
        t.start()
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    print(f"READY {port}", flush=True)
    conn, _ = listener.accept()
    rf = conn.makefile("rwb")
    try:
        for line in rf:
            text = line.decode("utf-8", "replace").strip()
            if not text:
                continue
            if text.startswith("SEND "):
                data = bytes.fromhex(text[5:])
                server.send_q.put(data)
                rf.write(b"QUEUED\n")
                rf.flush()
            elif text.startswith("POLL"):
                rf.write(("HEX " + server.take_collected().hex() + "\n").encode())
                rf.flush()
            elif text.startswith("GATE"):
                server.reader_gate.clear()
                rf.write(b"OK\n")
                rf.flush()
            elif text.startswith("UNGATE"):
                server.reader_gate.set()
                rf.write(b"OK\n")
                rf.flush()
            elif text.startswith("LATER "):
                # 在 ms 毫秒后自动放行读线程；单控制连接，避免并发命令串话。
                ms = int(text[6:])
                threading.Timer(ms / 1000.0, server.reader_gate.set).start()
                rf.write(b"OK\n")
                rf.flush()
            elif text.startswith("PING"):
                rf.write(b"PONG\n")
                rf.flush()
            elif text.startswith("EXIT"):
                rf.write(b"BYE\n")
                rf.flush()
                break
    finally:
        server.shutdown()
        conn.close()
        listener.close()


def main():
    name = sys.argv[1]
    out_cap = int(sys.argv[2])
    in_cap = int(sys.argv[3])
    serve(name, out_cap, in_cap)


if __name__ == "__main__":
    main()
