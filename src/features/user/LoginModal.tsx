import { useEffect, useRef, useState } from "react";
import { CheckCircle2, Eye, EyeOff, KeyRound, Lock, ShieldCheck, User, X } from "lucide-react";
import { useAppSession } from "../../state/index.ts";
import { LINX_LITE } from "../ningxia-map/perf.ts";
import "./login-modal.css";

type LoginModalProps = {
  open: boolean;
  onClose: () => void;
  onOpenUserPage?: () => void;
  databaseLabel?: string;
};

/** 左侧宝石蓝面板的行波电磁场背景动效；减少动效或低性能模式下绘制静态基准帧。 */
function TravelingWaveBackdrop() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const reducedMotion =
      LINX_LITE || window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    let rafId = 0;
    const startTime = performance.now();

    const resize = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = canvas.clientWidth || 320;
      const h = canvas.clientHeight || 440;
      canvas.width = Math.floor(w * dpr);
      canvas.height = Math.floor(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    };
    resize();

    const drawFrame = (t: number) => {
      const w = canvas.clientWidth || 320;
      const h = canvas.clientHeight || 440;
      ctx.clearRect(0, 0, w, h);

      // 坐标透视细网格
      ctx.strokeStyle = "rgba(232, 240, 252, 0.11)";
      ctx.lineWidth = 1;
      const step = 28;
      for (let x = 0; x <= w; x += step) {
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
      }
      for (let y = 0; y <= h; y += step) {
        ctx.beginPath();
        ctx.moveTo(0, y);
        ctx.lineTo(w, y);
        ctx.stroke();
      }

      // 三层行波浪涌色带（主题色：#165DFF / #0891B2 / #6366F1）
      const layers = [
        { yBase: h * 0.56, amp: 40, speed: 1.4, color: "rgba(56, 189, 248, 0.82)", width: 2.2 },
        { yBase: h * 0.63, amp: 30, speed: 1.05, color: "rgba(99, 102, 241, 0.72)", width: 1.7 },
        { yBase: h * 0.7, amp: 22, speed: 0.8, color: "rgba(8, 145, 178, 0.58)", width: 1.3 },
      ];

      layers.forEach((layer, li) => {
        ctx.beginPath();
        ctx.strokeStyle = layer.color;
        ctx.lineWidth = layer.width;
        const pulseX = ((t * 96 * layer.speed + li * 72) % (w + 120)) - 60;

        for (let x = 0; x <= w; x += 3) {
          const dist = (x - pulseX) / 34;
          const surge = Math.exp(-dist * dist) * Math.cos(dist * 3.8 - t * 5.2);
          const carrier = Math.sin(x * 0.025 + t * 1.2 + li) * 5;
          const y = layer.yBase - surge * layer.amp + carrier;
          if (x === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        ctx.stroke();

        const px = Math.max(0, Math.min(w, pulseX));
        const grad = ctx.createRadialGradient(px, layer.yBase, 1, px, layer.yBase, 20);
        grad.addColorStop(0, "rgba(255, 255, 255, 0.92)");
        grad.addColorStop(0.35, "rgba(56, 189, 248, 0.55)");
        grad.addColorStop(1, "rgba(56, 189, 248, 0)");
        ctx.fillStyle = grad;
        ctx.beginPath();
        ctx.arc(px, layer.yBase, 20, 0, Math.PI * 2);
        ctx.fill();
      });

      // 垂直扫描游标线
      const scanX = ((t * 58) % (w + 40)) - 20;
      const scanGrad = ctx.createLinearGradient(scanX - 24, 0, scanX + 2, 0);
      scanGrad.addColorStop(0, "rgba(56, 189, 248, 0)");
      scanGrad.addColorStop(1, "rgba(56, 189, 248, 0.28)");
      ctx.fillStyle = scanGrad;
      ctx.fillRect(scanX - 24, 0, 26, h);
    };

    if (reducedMotion) {
      drawFrame(1.4);
      return;
    }

    const tick = (now: number) => {
      drawFrame((now - startTime) * 0.001);
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
    const observer = new ResizeObserver(() => resize());
    observer.observe(canvas);
    return () => {
      cancelAnimationFrame(rafId);
      observer.disconnect();
    };
  }, []);

  return <canvas ref={canvasRef} className="cepri-login-canvas" aria-hidden="true" />;
}

/**
 * 单账密宝石蓝登录弹窗：
 * - 无角色选择切换，权限完全由后端 `/api/v2/auth/login` 与 `/api/v2/auth/me` 签发；
 * - 令牌只写入内存会话，不落盘 localStorage / sessionStorage / cookie。
 */
export function LoginModal({ open, onClose, onOpenUserPage, databaseLabel }: LoginModalProps) {
  const { setToken, refreshPrincipal, health, pushToast, fetchJson, principal, apiBaseUrl } = useAppSession();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [phase, setPhase] = useState<"idle" | "verifying" | "verified">("idle");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setPhase("idle");
    setErrorMsg(null);
    setPassword("");
    setShowPassword(false);
    setUsername((prev) => prev || principal?.subject || "");
    const timer = window.setTimeout(() => inputRef.current?.focus(), 40);
    return () => window.clearTimeout(timer);
  }, [open, principal?.subject]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && phase !== "verifying") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, phase, onClose]);

  if (!open) return null;

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    const account = username.trim();
    if (!account || !password) {
      setErrorMsg("请输入账号与密码。");
      return;
    }
    if (!health.online) {
      setErrorMsg("平台服务离线，暂无法校验凭据。");
      return;
    }
    setErrorMsg(null);
    setPhase("verifying");

    const result = await fetchJson<{ token?: string; session_token?: string }>("/api/v2/auth/login", "", {
      method: "POST",
      body: JSON.stringify({ username: account, password }),
    });
    setPassword("");

    if (!result.ok) {
      setPhase("idle");
      const msg =
        result.failure.status === 401
          ? "用户名或密码错误。"
          : result.failure.message || "登录失败，请稍后重试。";
      setErrorMsg(msg);
      return;
    }

    const nextToken = result.data.session_token ?? result.data.token;
    if (!nextToken) {
      setPhase("idle");
      setErrorMsg("登录响应缺少有效会话令牌。");
      return;
    }

    setToken(nextToken);
    await refreshPrincipal();
    setPhase("verified");
    pushToast("success", `已登录账号 ${account}。`);
    window.setTimeout(() => {
      onClose();
    }, 360);
  }

  return (
    <div
      className="cepri-login-backdrop"
      role="presentation"
      onClick={() => {
        if (phase !== "verifying") onClose();
      }}
    >
      <div
        className="cepri-login-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="cepri-login-title"
        data-region="auth.login.modal"
        onClick={(event) => event.stopPropagation()}
      >
        <button
          type="button"
          className="cepri-login-close"
          onClick={onClose}
          disabled={phase === "verifying"}
          aria-label="关闭登录弹窗"
        >
          <X size={16} aria-hidden="true" />
        </button>

        {/* 左侧宝石蓝展示区 */}
        <aside className="cepri-login-showcase">
          <TravelingWaveBackdrop />
          <div className="cepri-login-showcase-top">
            <div className="cepri-login-brand">
              <span className="cepri-login-brand-icon" aria-hidden="true">
                <svg width="20" height="20" viewBox="0 0 24 24" fill="none">
                  <path
                    d="M3.5 13H7.5L10 6.5L13.4 17.5L15.8 11.2H20.5"
                    stroke="#FFFFFF"
                    strokeWidth="2.1"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </span>
              <div>
                <strong>中电普瑞 CEPRI</strong>
                <small>TRAVELING-WAVE FAULT LOCATION</small>
              </div>
            </div>

            <div className="cepri-login-hero">
              <h2>
                分布式行波故障测距
                <br />
                安全接入控制台
              </h2>
              <p>
                统一管理单相高频行波采集终端、双端微秒配对测距引擎与省级地区隔离数据库。
              </p>
            </div>
          </div>

          <div className="cepri-login-showcase-foot">
            <div>
              <span>当前连接采集库</span>
              <strong>{databaseLabel || "以平台配置为准"}</strong>
            </div>
            <div>
              <span>认证服务接口</span>
              <code className="mono">{apiBaseUrl}</code>
            </div>
          </div>
        </aside>

        {/* 右侧单账密表单（无角色选择） */}
        <div className="cepri-login-form-pane">
          <div className="cepri-login-form-head">
            <span className="cepri-login-kicker">身份鉴权</span>
            <h3 id="cepri-login-title">{principal ? "切换调度账号" : "登录监控工作站"}</h3>
            <p>输入平台分配的账号与密码，权限与可操作范围由后台实时签发。</p>
          </div>

          <form className="cepri-login-form" onSubmit={(event) => void handleSubmit(event)}>
            <div className="cepri-login-field">
              <label htmlFor="cepri-login-username">账号</label>
              <div className="cepri-login-input-wrap">
                <User size={16} className="cepri-login-input-icon" aria-hidden="true" />
                <input
                  ref={inputRef}
                  id="cepri-login-username"
                  type="text"
                  value={username}
                  onChange={(event) => setUsername(event.target.value)}
                  autoComplete="username"
                  placeholder="请输入用户名"
                  disabled={phase === "verifying"}
                />
              </div>
            </div>

            <div className="cepri-login-field">
              <label htmlFor="cepri-login-password">密码</label>
              <div className="cepri-login-input-wrap">
                <Lock size={16} className="cepri-login-input-icon" aria-hidden="true" />
                <input
                  id="cepri-login-password"
                  type={showPassword ? "text" : "password"}
                  value={password}
                  onChange={(event) => setPassword(event.target.value)}
                  autoComplete="current-password"
                  placeholder="请输入访问密码"
                  disabled={phase === "verifying"}
                />
                <button
                  type="button"
                  className="cepri-login-eye"
                  onClick={() => setShowPassword((value) => !value)}
                  aria-label={showPassword ? "隐藏密码" : "显示密码"}
                >
                  {showPassword ? <EyeOff size={15} aria-hidden="true" /> : <Eye size={15} aria-hidden="true" />}
                </button>
              </div>
            </div>

            {errorMsg ? (
              <div className="cepri-login-error" role="alert">
                {errorMsg}
              </div>
            ) : null}

            <button
              type="submit"
              className={`cepri-login-submit ${phase === "verified" ? "is-verified" : ""}`}
              disabled={phase !== "idle" || !health.online}
            >
              {phase === "idle" && (
                <>
                  <KeyRound size={16} aria-hidden="true" />
                  <span>安全验证并登录</span>
                </>
              )}
              {phase === "verifying" && (
                <>
                  <ShieldCheck size={16} aria-hidden="true" />
                  <span>正在校验凭据…</span>
                </>
              )}
              {phase === "verified" && (
                <>
                  <CheckCircle2 size={16} aria-hidden="true" />
                  <span>认证通过</span>
                </>
              )}
            </button>
          </form>

          <div className="cepri-login-foot-note">
            <span>会话令牌仅驻留内存，关闭窗口自动失效。</span>
            {onOpenUserPage ? (
              <button
                type="button"
                className="cepri-login-link"
                onClick={() => {
                  onClose();
                  onOpenUserPage();
                }}
              >
                前往用户与权限页
              </button>
            ) : null}
          </div>
        </div>
      </div>
    </div>
  );
}
