import Check from "lucide-solid/icons/check";
import Copy from "lucide-solid/icons/copy";
import RefreshCw from "lucide-solid/icons/refresh-cw";
import { createSignal, onCleanup, onMount, Show } from "solid-js";
import type { VpnApi } from "../api";
import { MinimizeButton } from "./MinimizeButton";

const PERMANENT_PAIR_ERR = /expired|410|unauthorized|forbidden|invalid/i;
const PAIR_RETRY_DELAYS_MS = [2000, 3000, 5000, 8000, 12000];

interface AuthViewProps {
  api: VpnApi;
  killswitchLocked?: boolean;
  unlockBusy?: boolean;
  onUnlockKillswitch?: () => void;
  onAuthenticated: () => void;
  onMinimize?: () => void;
}

export function AuthView(props: AuthViewProps) {
  const [pairCode, setPairCode] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [copied, setCopied] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  let unmounted = false;
  let flowSeq = 0;
  let pollTimer: number | undefined;
  let retryTimer: number | undefined;
  let copiedTimer: number | undefined;
  const clearPoll = () => {
    if (pollTimer !== undefined) {
      window.clearInterval(pollTimer);
      pollTimer = undefined;
    }
  };
  const clearRetry = () => {
    if (retryTimer !== undefined) {
      window.clearTimeout(retryTimer);
      retryTimer = undefined;
    }
  };
  onCleanup(() => {
    unmounted = true;
    clearPoll();
    clearRetry();
    if (copiedTimer !== undefined) {
      window.clearTimeout(copiedTimer);
      copiedTimer = undefined;
    }
  });

  onMount(() => {
    void startPairFlow(0);
  });

  async function copyPairCode() {
    const code = pairCode();
    if (!code) return;
    let ok = false;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(code);
        ok = true;
      } catch {
        // Fallback below when async clipboard permission is unavailable
      }
    }
    if (!ok && typeof document !== "undefined") {
      try {
        const ta = document.createElement("textarea");
        ta.value = code;
        ta.setAttribute("readonly", "");
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        ok = document.execCommand("copy");
        ta.remove();
      } catch {
        ok = false;
      }
    }
    if (!ok) {
      setError("Clipboard unavailable — copy the pairing code manually.");
      return;
    }
    setCopied(true);
    if (copiedTimer !== undefined) window.clearTimeout(copiedTimer);
    copiedTimer = window.setTimeout(() => {
      copiedTimer = undefined;
      setCopied(false);
    }, 1800);
  }

  async function startPairFlow(retryIndex = 0) {
    const seq = ++flowSeq;
    clearPoll();
    clearRetry();
    setError(null);
    setCopied(false);
    setBusy(true);
    try {
      const resp = await props.api.createRemoteLogin();
      if (unmounted || seq !== flowSeq) return;
      setPairCode(resp.code);
      const hash = resp.hash;
      const expiresAt = resp.expiresAt;
      pollTimer = window.setInterval(async () => {
        if (unmounted || seq !== flowSeq) return;
        if (expiresAt && Date.now() / 1000 > expiresAt) {
          clearPoll();
          setError("Pairing code expired. Request a new code.");
          return;
        }
        try {
          const auth = await props.api.pollRemoteLogin(hash);
          if (unmounted || seq !== flowSeq) return;
          if (auth.token) {
            clearPoll();
            props.onAuthenticated();
          }
        } catch (err) {
          if (unmounted || seq !== flowSeq) return;
          const msg = String(err);
          if (PERMANENT_PAIR_ERR.test(msg)) {
            clearPoll();
            setError(msg);
          }
        }
      }, 3000);
    } catch (e) {
      if (unmounted || seq !== flowSeq) return;
      const msg = String(e);
      setError(msg);
      if (!PERMANENT_PAIR_ERR.test(msg) && retryIndex < PAIR_RETRY_DELAYS_MS.length) {
        const delayMs = PAIR_RETRY_DELAYS_MS[retryIndex];
        retryTimer = window.setTimeout(() => {
          retryTimer = undefined;
          if (!unmounted && seq === flowSeq) {
            void startPairFlow(retryIndex + 1);
          }
        }, delayMs);
      }
    } finally {
      if (!unmounted && seq === flowSeq) {
        setBusy(false);
      }
    }
  }

  return (
    <div class="auth-shell">
      <div class="auth-top">
        <div class="auth-brand">
          <div class="auth-title">
            H<span>A</span>DAL
          </div>
        </div>
        <Show when={props.onMinimize}>
          {(onMinimize) => <MinimizeButton onClick={onMinimize()} />}
        </Show>
      </div>

      <div class="auth-center">
        <Show when={error()}>
          {(msg) => (
            <div class="alert-box" role="alert" style={{ "margin-bottom": "10px" }}>
              <span class="alert-msg">{msg()}</span>
            </div>
          )}
        </Show>

        <div class="auth-card">
          <div class="pair-box">
            <div class="pair-head">
              <span class="field-label">Login Code</span>
              <button
                type="button"
                class="pair-refresh"
                aria-label="New code"
                disabled={busy()}
                onClick={() => void startPairFlow(0)}
              >
                <RefreshCw size={11} strokeWidth={2.2} />
                <span>{busy() ? "Wait…" : "New"}</span>
              </button>
            </div>
            <div class="pair-code">{pairCode() ?? "------"}</div>
            <div class="pair-meta">My account → Enter login code</div>
          </div>

          <div class="dual" style={{ "margin-bottom": 0 }}>
            <button
              type="button"
              class="btn-surf"
              data-spot=""
              onClick={() => void props.api.openExternal("https://my.surfshark.com")}
            >
              Open Web
            </button>
            <button
              type="button"
              class="btn-pri"
              data-spot=""
              disabled={!pairCode()}
              aria-label={copied() ? "Pairing code copied" : "Copy pairing code"}
              onClick={() => void copyPairCode()}
            >
              <Show when={copied()} fallback={<Copy size={15} strokeWidth={2.2} />}>
                <Check size={15} strokeWidth={2.4} />
              </Show>
              <span>{copied() ? "Copied!" : "Copy Code"}</span>
            </button>
          </div>
        </div>

        <Show when={props.killswitchLocked && Boolean(props.onUnlockKillswitch)}>
          <div class="auth-lock-bar" role="status">
            <div class="auth-lock-copy">
              <strong>Killswitch locked</strong>
              <span>Web sign-in is blocked on this device until unlocked.</span>
            </div>
            <button
              type="button"
              class="btn-danger-soft auth-lock-btn"
              data-spot=""
              disabled={props.unlockBusy}
              onClick={() => props.onUnlockKillswitch?.()}
            >
              {props.unlockBusy ? "Unlocking…" : "Unlock Killswitch"}
            </button>
          </div>
        </Show>
      </div>

      <div class="auth-footer">
        <span>Unofficial client · Not affiliated with Surfshark B.V.</span>
      </div>
    </div>
  );
}
