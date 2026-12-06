import { useEffect, useRef, useState } from "react";
import Guacamole, {
  type Client as GuacClient,
  type SessionRecording as GuacSessionRecording,
} from "guacamole-common-js";
import { api } from "../lib/ipc";
import { useAppStore } from "../store/useAppStore";
import type {
  GuacDaemonStatus,
  GuacProtocol,
  GuacRecordingInfo,
  GuacSessionInfo,
} from "../types/models";

export function GuacamoleView() {
  const showToast = useAppStore((s) => s.showToast);
  const setError = useAppStore((s) => s.setError);

  const [daemon, setDaemon] = useState<GuacDaemonStatus | null>(null);
  const [recordings, setRecordings] = useState<GuacRecordingInfo[]>([]);
  const [guacdHost, setGuacdHost] = useState("127.0.0.1");
  const [guacdPort, setGuacdPort] = useState(4822);

  const [protocol, setProtocol] = useState<GuacProtocol>("Vnc");
  const [hostname, setHostname] = useState("127.0.0.1");
  const [port, setPort] = useState(5900);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [recordSession, setRecordSession] = useState(true);
  const [label, setLabel] = useState("agent-sandbox");

  const [activeSession, setActiveSession] = useState<GuacSessionInfo | null>(null);
  const [connectionState, setConnectionState] = useState<string>("Idle");
  const [replayPlaying, setReplayPlaying] = useState(false);
  const [replayLabel, setReplayLabel] = useState<string | null>(null);
  const [replayPosMs, setReplayPosMs] = useState(0);
  const [replayDurMs, setReplayDurMs] = useState(0);

  const canvasMountRef = useRef<HTMLDivElement | null>(null);
  const clientRef = useRef<GuacClient | null>(null);
  const recordingRef = useRef<GuacSessionRecording | null>(null);

  const refreshStatus = async () => {
    try {
      const [st, recs] = await Promise.all([
        api.guacStatus(guacdHost, guacdPort),
        api.guacRecordingsList(),
      ]);
      setDaemon(st);
      setRecordings(recs);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void refreshStatus();
    return () => {
      try {
        clientRef.current?.disconnect();
        recordingRef.current?.abort();
      } catch {
        // ignore cleanup errors
      }
    };
  }, []);

  const clearDisplay = () => {
    if (clientRef.current) {
      try {
        clientRef.current.disconnect();
      } catch {
        // ignore
      }
      clientRef.current = null;
    }
    if (recordingRef.current) {
      try {
        recordingRef.current.abort();
      } catch {
        // ignore
      }
      recordingRef.current = null;
    }
    if (canvasMountRef.current) {
      canvasMountRef.current.innerHTML = "";
    }
    setActiveSession(null);
    setReplayLabel(null);
    setReplayPlaying(false);
    setConnectionState("Idle");
  };

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault();
    clearDisplay();
    try {
      setConnectionState("Connecting…");
      const session = await api.guacConnect({
        protocol,
        hostname: hostname.trim(),
        port,
        username: username.trim() || null,
        password: password || null,
        width: 1280,
        height: 800,
        guacd_host: guacdHost.trim() || "127.0.0.1",
        guacd_port: guacdPort,
        record_session: recordSession,
        label: label.trim() || null,
      });
      setActiveSession(session);

      const tunnel = new Guacamole.WebSocketTunnel(session.ws_url);
      const client = new Guacamole.Client(tunnel);
      clientRef.current = client;

      const displayEl = client.getDisplay().getElement();
      if (canvasMountRef.current) {
        canvasMountRef.current.innerHTML = "";
        canvasMountRef.current.appendChild(displayEl);
      }

      const mouse = new Guacamole.Mouse(displayEl);
      mouse.onmousedown = mouse.onmouseup = mouse.onmousemove = (ms) => {
        client.sendMouseState(ms);
      };
      const keyboard = new Guacamole.Keyboard(document);
      keyboard.onkeydown = (keysym) => {
        client.sendKeyEvent(1, keysym);
      };
      keyboard.onkeyup = (keysym) => {
        client.sendKeyEvent(0, keysym);
      };

      client.onstatechange = (st) => {
        const names = [
          "Idle",
          "Connecting…",
          "Waiting…",
          "Connected",
          "Disconnecting…",
          "Disconnected",
        ];
        setConnectionState(names[st] ?? `State ${st}`);
      };
      client.onerror = (err) => {
        setConnectionState(`Error (${err.code})`);
        setError(new Error(err.message ?? `Guacamole protocol error ${err.code}`));
      };

      client.connect();
      showToast(`✔ Opened Guacamole ${protocol} tunnel to ${session.target}`);
    } catch (err) {
      setConnectionState("Error");
      setError(err);
    }
  };

  const playGuacData = (title: string, rawGuac: string) => {
    clearDisplay();
    try {
      const blob = new Blob([rawGuac], { type: "application/octet-stream" });
      const rec = new Guacamole.SessionRecording(blob);
      recordingRef.current = rec;
      setReplayLabel(title);
      setConnectionState("Replay Ready");

      if (canvasMountRef.current) {
        canvasMountRef.current.innerHTML = "";
        canvasMountRef.current.appendChild(rec.getDisplay().getElement());
      }

      rec.onload = () => {
        setReplayDurMs(rec.getDuration());
        rec.play();
      };
      rec.onplay = () => {
        setReplayPlaying(true);
        setConnectionState("Replaying .guac");
      };
      rec.onpause = () => {
        setReplayPlaying(false);
        setConnectionState("Replay Paused");
      };
      rec.onseek = (pos) => {
        setReplayPosMs(pos);
      };
    } catch (err) {
      setError(err);
    }
  };

  const handleLoadDemoRecording = async () => {
    try {
      const raw = await api.guacDemoRecording();
      playGuacData("Sample Sandbox Verification Replay (.guac)", raw);
      showToast("▶ Loaded built-in Apache Guacamole .guac demo recording");
    } catch (err) {
      setError(err);
    }
  };

  const handleOpenSavedRecording = async (recInfo: GuacRecordingInfo) => {
    try {
      const raw = await api.guacRecordingRead(recInfo.id);
      playGuacData(recInfo.label, raw);
    } catch (err) {
      setError(err);
    }
  };

  return (
    <div className="flex h-full flex-col gap-4 overflow-y-auto p-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="m-0 text-lg font-semibold">
            Live Sandboxes &amp; Visual Replay (Apache Guacamole)
          </h1>
          <p className="m-0 mt-1 text-xs" style={{ color: "var(--bh-muted)" }}>
            Zero-Java native Rust WebSocket tunnel speaking the Apache Guacamole protocol directly to{" "}
            <code className="bh-mono">guacd</code> (<code className="bh-mono">apache/guacamole-server</code>) for
            isolated VNC, RDP, SSH &amp; Kubernetes agent workspaces with <code className="bh-mono">.guac</code> visual replay.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <span
            role="status"
            style={{
              borderColor: daemon?.reachable
                ? "var(--bh-success)"
                : "var(--bh-attention)",
              color: daemon?.reachable
                ? "var(--bh-success)"
                : "var(--bh-attention)",
              borderRadius: "var(--bh-radius-control)",
            }}
            className="border px-2.5 py-1 text-xs font-semibold"
          >
            {daemon?.reachable
              ? `✔ guacd Online (${daemon.guacd_host}:${daemon.guacd_port})`
              : `○ guacd Offline (${guacdHost}:${guacdPort})`}
          </span>
          <button
            type="button"
            className="bh-btn text-xs"
            onClick={() => void refreshStatus()}
          >
            ↻ Probe guacd
          </button>
          <button
            type="button"
            className="bh-btn bh-btn-primary text-xs"
            onClick={() => void handleLoadDemoRecording()}
          >
            ▶ Load Sample .guac Demo
          </button>
        </div>
      </div>

      {daemon && !daemon.reachable && (
        <div
          style={{
            backgroundColor: "var(--bh-surface-elevated)",
            borderColor: "var(--bh-border)",
            borderRadius: "var(--bh-radius-control)",
          }}
          className="border p-3 text-xs"
        >
          <div style={{ color: "var(--bh-text)" }}>{daemon.message}</div>
          <div className="bh-mono mt-1.5" style={{ color: "var(--bh-info)" }}>
            docker compose -f docker/guacamole-sandbox.compose.yml --profile sandbox up -d
          </div>
        </div>
      )}

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        {/* Connection Form + Recordings */}
        <div className="flex flex-col gap-4">
          <form
            onSubmit={(e) => void handleConnect(e)}
            style={{
              backgroundColor: "var(--bh-surface)",
              borderColor: "var(--bh-border)",
              borderRadius: "var(--bh-radius-panel)",
            }}
            className="flex flex-col gap-2.5 border p-4 text-xs"
          >
            <h2 className="m-0 text-sm font-semibold">Connect to Agent Sandbox</h2>
            <div className="grid grid-cols-2 gap-2">
              <label className="flex flex-col gap-1">
                <span>Protocol</span>
                <select
                  className="bh-input"
                  value={protocol}
                  onChange={(e) => {
                    const p = e.target.value as GuacProtocol;
                    setProtocol(p);
                    setPort(p === "Vnc" ? 5900 : p === "Rdp" ? 3389 : p === "Ssh" ? 22 : 443);
                  }}
                >
                  <option value="Vnc">VNC (Desktop / Browser)</option>
                  <option value="Ssh">SSH (Remote Shell)</option>
                  <option value="Rdp">RDP (Windows / XRDP)</option>
                  <option value="Kubernetes">Kubernetes Pod</option>
                </select>
              </label>
              <label className="flex flex-col gap-1">
                <span>Target Port</span>
                <input
                  type="number"
                  min={1}
                  max={65535}
                  className="bh-input bh-mono"
                  value={port}
                  onChange={(e) => setPort(Number(e.target.value) || 5900)}
                />
              </label>
            </div>

            <label className="flex flex-col gap-1">
              <span>Target Host</span>
              <input
                required
                type="text"
                className="bh-input bh-mono"
                value={hostname}
                onChange={(e) => setHostname(e.target.value)}
              />
            </label>

            <div className="grid grid-cols-2 gap-2">
              <label className="flex flex-col gap-1">
                <span>Username (optional)</span>
                <input
                  type="text"
                  className="bh-input"
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                />
              </label>
              <label className="flex flex-col gap-1">
                <span>Password (in-memory)</span>
                <input
                  type="password"
                  className="bh-input"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                />
              </label>
            </div>

            <div className="grid grid-cols-2 gap-2">
              <label className="flex flex-col gap-1">
                <span>guacd Host</span>
                <input
                  type="text"
                  className="bh-input bh-mono"
                  value={guacdHost}
                  onChange={(e) => setGuacdHost(e.target.value)}
                />
              </label>
              <label className="flex flex-col gap-1">
                <span>guacd Port</span>
                <input
                  type="number"
                  className="bh-input bh-mono"
                  value={guacdPort}
                  onChange={(e) => setGuacdPort(Number(e.target.value) || 4822)}
                />
              </label>
            </div>

            <div className="flex items-center justify-between gap-2 pt-1">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={recordSession}
                  onChange={(e) => setRecordSession(e.target.checked)}
                />
                Record <code className="bh-mono">.guac</code> replay
              </label>
              <input
                type="text"
                aria-label="Recording label"
                className="bh-input bh-mono w-32 py-0.5"
                value={label}
                onChange={(e) => setLabel(e.target.value)}
              />
            </div>

            <div className="flex gap-2 pt-1">
              <button type="submit" className="bh-btn bh-btn-primary flex-1">
                Connect via Rust Tunnel
              </button>
              {(activeSession || replayLabel) && (
                <button type="button" className="bh-btn" onClick={clearDisplay}>
                  Disconnect
                </button>
              )}
            </div>
          </form>

          <section
            style={{
              backgroundColor: "var(--bh-surface)",
              borderColor: "var(--bh-border)",
              borderRadius: "var(--bh-radius-panel)",
            }}
            className="flex flex-col gap-2 border p-4 text-xs"
          >
            <h2 className="m-0 text-sm font-semibold">
              Saved .guac Recordings ({recordings.length})
            </h2>
            {recordings.length === 0 ? (
              <div style={{ color: "var(--bh-muted)" }}>
                No recorded sessions yet. Enable <strong>Record .guac replay</strong> when connecting, or click{" "}
                <strong>▶ Load Sample .guac Demo</strong> above.
              </div>
            ) : (
              <div className="flex flex-col gap-1.5">
                {recordings.map((r) => (
                  <button
                    key={r.id}
                    type="button"
                    className="bh-btn justify-between text-left"
                    onClick={() => void handleOpenSavedRecording(r)}
                  >
                    <span className="truncate bh-mono">{r.label}</span>
                    <span style={{ color: "var(--bh-muted)" }}>
                      {(r.bytes / 1024).toFixed(1)} KB
                    </span>
                  </button>
                ))}
              </div>
            )}
          </section>
        </div>

        {/* Live Canvas / Replay Viewport */}
        <section
          style={{
            backgroundColor: "var(--bh-surface)",
            borderColor: "var(--bh-border)",
            borderRadius: "var(--bh-radius-panel)",
          }}
          className="flex min-h-[420px] flex-col gap-3 border p-4 lg:col-span-2"
        >
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
            <div className="font-semibold">
              {activeSession
                ? `Live Session: ${activeSession.protocol} → ${activeSession.target}`
                : replayLabel
                ? `Visual Replay: ${replayLabel}`
                : "Guacamole HTML5 Canvas Viewport"}
            </div>
            <span className="bh-mono" style={{ color: "var(--bh-muted)" }}>
              Status: {connectionState}
            </span>
          </div>

          {replayLabel && (
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <button
                type="button"
                className="bh-btn py-1"
                onClick={() => {
                  const rec = recordingRef.current;
                  if (!rec) return;
                  if (rec.isPlaying()) rec.pause();
                  else rec.play();
                }}
              >
                {replayPlaying ? "❚❚ Pause" : "▶ Play"}
              </button>
              <button
                type="button"
                className="bh-btn py-1"
                onClick={() => recordingRef.current?.seek(0)}
              >
                ⏮ Restart
              </button>
              <span className="bh-mono" style={{ color: "var(--bh-muted)" }}>
                {(replayPosMs / 1000).toFixed(1)}s / {(replayDurMs / 1000).toFixed(1)}s
              </span>
            </div>
          )}

          <div
            ref={canvasMountRef}
            style={{
              backgroundColor: "var(--bh-surface-elevated)",
              borderColor: "var(--bh-border)",
              borderRadius: "var(--bh-radius-control)",
            }}
            className="flex min-h-[340px] flex-1 items-center justify-center overflow-auto border p-2"
          >
            {!activeSession && !replayLabel && (
              <div className="max-w-md text-center text-xs" style={{ color: "var(--bh-muted)" }}>
                Connect to any local or remote <code className="bh-mono">guacd</code> VNC / SSH / RDP sandbox, or click{" "}
                <strong>▶ Load Sample .guac Demo</strong> to preview Apache Guacamole frame replay directly inside Beehaven.
              </div>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
