import { useEffect, useRef, useState } from "react";
import { PageState, type UiState } from "../shared/PageState";
import {
  useAppSession,
  CHANGE_PASSWORD_SUCCESS_MESSAGE,
  EMPTY_NEW_PASSWORD_MESSAGE,
  INVALID_OLD_PASSWORD_MESSAGE,
  changePasswordFailureMessage,
} from "../../state/index.ts";

const CONFIRM_MISMATCH_MESSAGE = "两次输入的新密码不一样，请再核对一遍。";
const OFFLINE_MESSAGE = "平台没连上，暂时改不了密码：请稍后重试，或联系平台维护人员。";
const LOADING_MESSAGE = "正在修改…";
const GENERIC_FAILURE_MESSAGE = "修改失败，请稍后重试。";

function thrownCode(err: unknown): unknown {
  if (!err || typeof err !== "object") return undefined;
  return (err as { code?: unknown }).code;
}

function isInvalidOldPassword(err: unknown): boolean {
  return thrownCode(err) === "invalid_old_password";
}

function isEmptyNewPassword(err: unknown): boolean {
  return thrownCode(err) === "empty_new_password";
}

function isUnauthorized(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  return (err as { status?: unknown }).status === 401;
}

type FocusTarget = "old" | "new";

type NewFieldErrorSource = "frontend" | "server";

function derivePageAnchor(input: {
  online: boolean;
  busy: boolean;
  topError: string | null;
  oldError: string | null;
  newError: string | null;
  newErrorSource: NewFieldErrorSource | null;
  confirmError: string | null;
}): { state: UiState; reason?: string } {
  if (!input.online) return { state: "offline" };
  if (input.busy) return { state: "loading" };
  if (input.topError) return { state: "error", reason: "http_error" };
  if (input.oldError) return { state: "error", reason: "invalid_old_password" };
  if (input.newError && input.newErrorSource === "server") {
    return { state: "error", reason: "empty_new_password" };
  }
  if (input.newError || input.confirmError) return { state: "error" };
  return { state: "real" };
}

export function ChangePasswordPanel() {
  const { token, principal, health, changePassword } = useAppSession();
  const [oldPassword, setOldPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [oldError, setOldError] = useState<string | null>(null);
  const [newError, setNewError] = useState<string | null>(null);
  const [newErrorSource, setNewErrorSource] = useState<NewFieldErrorSource | null>(null);
  const [confirmError, setConfirmError] = useState<string | null>(null);
  const [topError, setTopError] = useState<string | null>(null);
  const [topSuccess, setTopSuccess] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [focusAfterBusy, setFocusAfterBusy] = useState<FocusTarget | null>(null);
  const oldInputRef = useRef<HTMLInputElement>(null);
  const newInputRef = useRef<HTMLInputElement>(null);
  const abortRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (busy || focusAfterBusy === null) return;
    if (focusAfterBusy === "old") {
      oldInputRef.current?.focus();
    } else {
      newInputRef.current?.focus();
    }
    setFocusAfterBusy(null);
  }, [busy, focusAfterBusy]);

  if (!token || !principal) {
    return null;
  }

  const fieldsDisabled = busy || !health.online;

  function shouldIgnoreOutcome(signal: AbortSignal): boolean {
    return !mountedRef.current || signal.aborted;
  }

  async function onSubmit(event: React.FormEvent) {
    event.preventDefault();
    setOldError(null);
    setNewError(null);
    setNewErrorSource(null);
    setConfirmError(null);
    setTopError(null);
    setTopSuccess(null);

    if (!health.online) {
      return;
    }

    if (newPassword.length === 0) {
      setNewError(EMPTY_NEW_PASSWORD_MESSAGE);
      setNewErrorSource("frontend");
      return;
    }
    if (newPassword !== confirmPassword) {
      setConfirmError(CONFIRM_MISMATCH_MESSAGE);
      return;
    }

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setBusy(true);
    try {
      await changePassword({
        oldPassword,
        newPassword,
        signal: controller.signal,
      });
      if (shouldIgnoreOutcome(controller.signal)) return;
      setOldPassword("");
      setNewPassword("");
      setConfirmPassword("");
      setTopSuccess(CHANGE_PASSWORD_SUCCESS_MESSAGE);
    } catch (err) {
      if (shouldIgnoreOutcome(controller.signal)) return;
      if (isInvalidOldPassword(err)) {
        setOldPassword("");
        setOldError(INVALID_OLD_PASSWORD_MESSAGE);
        setFocusAfterBusy("old");
        return;
      }
      if (isEmptyNewPassword(err)) {
        setNewError(EMPTY_NEW_PASSWORD_MESSAGE);
        setNewErrorSource("server");
        setFocusAfterBusy("new");
        return;
      }
      if (isUnauthorized(err)) {
        return;
      }
      const detail = changePasswordFailureMessage(err);
      setTopError(detail ? `修改失败：${detail}` : GENERIC_FAILURE_MESSAGE);
    } finally {
      if (shouldIgnoreOutcome(controller.signal)) return;
      setBusy(false);
    }
  }

  const { state: uiState, reason: uiReason } = derivePageAnchor({
    online: health.online,
    busy,
    topError,
    oldError,
    newError,
    newErrorSource,
    confirmError,
  });

  return (
    <PageState region="user.password" state={uiState} reason={uiReason}>
      <hr />
      <h2>修改密码</h2>
      {topSuccess ? <p className="badge success">{topSuccess}</p> : null}
      {topError ? <p className="badge danger">{topError}</p> : null}
      {!health.online ? <p className="small-label">{OFFLINE_MESSAGE}</p> : null}
      {busy ? <p className="small-label">{LOADING_MESSAGE}</p> : null}
      <form className="filters" onSubmit={(e) => void onSubmit(e)}>
        <label>
          旧密码
          <input
            ref={oldInputRef}
            type="password"
            autoComplete="current-password"
            value={oldPassword}
            disabled={fieldsDisabled}
            onChange={(e) => setOldPassword(e.target.value)}
          />
        </label>
        {oldError ? <p className="small-label badge warning">{oldError}</p> : null}
        <label>
          新密码
          <input
            ref={newInputRef}
            type="password"
            autoComplete="new-password"
            value={newPassword}
            disabled={fieldsDisabled}
            onChange={(e) => setNewPassword(e.target.value)}
          />
        </label>
        {newError ? <p className="small-label badge warning">{newError}</p> : null}
        <label>
          确认新密码
          <input
            type="password"
            autoComplete="new-password"
            value={confirmPassword}
            disabled={fieldsDisabled}
            onChange={(e) => setConfirmPassword(e.target.value)}
          />
        </label>
        {confirmError ? <p className="small-label badge warning">{confirmError}</p> : null}
        <button type="submit" className="primary" disabled={fieldsDisabled}>
          修改密码
        </button>
      </form>
    </PageState>
  );
}
