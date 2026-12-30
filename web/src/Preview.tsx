import { useCallback, useEffect, useRef, useState } from "react";
import Hls from "hls.js";
import { LivePath, whepPlay } from "./api";

/** How long WebRTC gets to connect before HLS takes over. */
const WEBRTC_PATIENCE_MS = 6000;

export default function Preview({ live, relayed }: { live: LivePath[]; relayed: string | null }) {
  const [chosen, setChosen] = useState<string | null>(null);
  const path = live.find((l) => l.path === chosen)?.path ?? relayed;

  return (
    <section className="card">
      <div className="card-head">
        <h2>Preview</h2>
        {path && live.length > 1 && (
          <select aria-label="Stream to preview" value={path} onChange={(e) => setChosen(e.target.value)}>
            {live.map((l) => (
              <option key={l.path}>{l.path}</option>
            ))}
          </select>
        )}
      </div>
      {path ? (
        <Screen key={path} path={path} />
      ) : (
        <p className="hint">Nothing is live right now. Start OBS or play a file, then look here.</p>
      )}
    </section>
  );
}

function Screen({ path }: { path: string }) {
  const video = useRef<HTMLVideoElement>(null);
  /** Ends whatever is playing. */
  const end = useRef<(() => void) | null>(null);
  // HLS is the default because it has sound: WebRTC cannot carry the AAC audio
  // that OBS and the built-in player send.
  const [mode, setMode] = useState<"hls" | "webrtc">("hls");
  const [playing, setPlaying] = useState(false);
  const [note, setNote] = useState<string | null>(null);

  const stop = useCallback((why: string | null = null) => {
    end.current?.();
    end.current = null;
    setPlaying(false);
    setNote(why);
  }, []);
  useEffect(() => () => end.current?.(), []);

  const startHls = (why: string | null = null) => {
    const v = video.current!;
    const src = `/api/v1/hls/${path}/index.m3u8`;
    stop(why);
    setMode("hls");
    setPlaying(true);
    if (Hls.isSupported()) {
      const hls = new Hls({ liveSyncDurationCount: 2, maxBufferLength: 10, backBufferLength: 30 });
      // A stream that just started has a gap at the beginning, and hls.js can get
      // stuck in it. Go to where the video is.
      const skipGap = window.setInterval(() => {
        const from = v.buffered.length ? v.buffered.start(0) : 0;
        if (v.currentTime < from && v.readyState < 3) v.currentTime = from;
      }, 1000);
      end.current = () => {
        window.clearInterval(skipGap);
        hls.destroy();
      };
      hls.on(Hls.Events.MANIFEST_PARSED, () => void v.play().catch(() => {}));
      hls.on(Hls.Events.ERROR, (_event, data) => {
        if (data.fatal) stop(`The preview stopped (${data.details}).`);
      });
      hls.loadSource(src);
      hls.attachMedia(v);
    } else {
      v.src = src; // Safari on iOS plays it by itself
      end.current = () => {
        v.removeAttribute("src");
        v.load();
      };
    }
  };

  const startWebrtc = async () => {
    const v = video.current!;
    stop();
    setPlaying(true);
    let cancelled = false;
    let pc: RTCPeerConnection | null = null;
    let patience = 0;
    end.current = () => {
      cancelled = true;
      window.clearTimeout(patience);
      pc?.close();
      v.srcObject = null;
    };
    const giveUp = () => {
      if (!cancelled) startHls("WebRTC cannot play this stream here, so this is HLS.");
    };
    try {
      pc = await whepPlay(path, (stream) => {
        // It would cover up whatever is playing by now.
        if (!cancelled && v.srcObject !== stream) v.srcObject = stream;
      });
      if (cancelled) return pc.close();
      // MediaMTX hangs up on streams browsers cannot decode over WebRTC (most
      // often H.264 with B-frames); inside Docker it never connects at all.
      const connection = pc;
      const check = () => {
        window.clearTimeout(patience);
        if (connection.connectionState === "failed" || connection.connectionState === "closed") giveUp();
        else if (connection.connectionState !== "connected") patience = window.setTimeout(giveUp, WEBRTC_PATIENCE_MS);
      };
      connection.onconnectionstatechange = check;
      check();
    } catch {
      giveUp();
    }
  };

  return (
    <div className="preview">
      <video ref={video} autoPlay playsInline muted controls={playing} />
      <div className="preview-controls">
        <div className="seg" role="group" aria-label="Preview method">
          {(["hls", "webrtc"] as const).map((m) => (
            <button
              key={m}
              type="button"
              className={`seg-btn${mode === m ? " active" : ""}`}
              aria-pressed={mode === m}
              title={m === "hls" ? "With sound, a few seconds behind" : "Without sound, almost no delay"}
              onClick={() => {
                stop();
                setMode(m);
              }}
            >
              {m === "hls" ? "HLS" : "WebRTC"}
            </button>
          ))}
        </div>
        {playing ? (
          <button type="button" className="btn" onClick={() => stop()}>
            Stop preview
          </button>
        ) : (
          <button type="button" className="btn btn-primary" onClick={() => (mode === "hls" ? startHls() : startWebrtc())}>
            Start preview
          </button>
        )}
        <span className="hint mono">{path}</span>
      </div>
      {note && <p className="hint">{note}</p>}
    </div>
  );
}
