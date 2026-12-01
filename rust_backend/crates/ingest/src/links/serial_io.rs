//! 生产串口适配器。115200/8N1，读超时只表示暂无字节。测试不调用 `open_serial`。

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::links::driver::Transport;

pub struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
}

pub fn open_serial(name: &str, baud: u32) -> io::Result<SerialTransport> {
    let port = serialport::new(name, baud)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(20))
        .open()
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok(SerialTransport { port })
}

impl Transport for SerialTransport {
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.port.read(buf)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.port.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.port.flush()
    }
}
