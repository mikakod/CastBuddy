// Typed client for the CastBuddy REST API.

export interface Destination {
  id: string;
  name: string;
  url: string;
  key: string;
  enabled: boolean;
  accept_any_certificate: boolean;
}

export interface DestinationStatus extends Destination {
  /** The URL without anything secret in it. */
  shown_url: string;
  state: "running" | "connecting" | "waiting" | "backoff" | "stopped";
  last_error: string | null;
  logs: string[];
}

export interface DestinationInput {
  name: string;
  url: string;
  key: string;
  /** rtmps:// only: for one's own server with a self-signed certificate. */
  accept_any_certificate: boolean;
}

export interface LivePath {
  path: string;
  /** People watching through share links. */
  viewers: number;
}

export interface StatusReply {
  version: string;
  /** Problems the operator should know about, in plain words. */
  warnings: string[];
  mediamtx_reachable: boolean;
  mediamtx_error: string | null;
  mediamtx_mode: "managed" | "external";
  /** Running in Docker: there is no screen, and OBS is on the outside. */
  in_container: boolean;
  /** The stream that relays follow. */
  ingest_path: string | null;
  live_paths: LivePath[];
  /** What share links start with; null = this page's host + `public_port`. */
  share_base: string | null;
  public_port: number;
  /** True if share links only work on this computer so far. */
  shares_local_only: boolean;
  /** Viewers per share id, only for links somebody is watching. */
  share_viewers: Record<string, number>;
  destinations: DestinationStatus[];
}

export interface SourcesReply {
  /** What to enter in OBS on this machine. */
  obs_url: string;
  obs_key: string;
  /** From where a stream key can be used. */
  guest_reach: "local" | "network" | "internet" | "unknown";
}

export interface VlcReply {
  command: string;
  note: string;
}

export interface PlayerStatus {
  active: boolean;
  source: string | null;
  title: string | null;
  paused: boolean;
  time_pos: number;
  duration: number | null;
  monitor: boolean;
  error: string | null;
}

export interface BrowseReply {
  /** Folder below the media folder; "" = the media folder itself. */
  dir: string;
  parent: string | null;
  entries: { name: string; is_dir: boolean }[];
}

export interface PublishKey {
  id: string;
  name: string;
  path: string;
  /** The secret part of `obs_key` and `obs_url`. */
  key: string;
  enabled: boolean;
  /** For OBS: "Server" and "Stream Key". */
  obs_server: string;
  obs_key: string;
  /** Both in one, for ffmpeg and VLC. */
  obs_url: string;
}

export interface Share {
  /** The secret part of `path`. */
  id: string;
  name: string;
  kind: "live" | "file" | "folder";
  target: string;
  /** Unix seconds; 0 = never. */
  expires: number;
  /** URL path on the share server. */
  path: string;
}

export interface ShareInput {
  name: string;
  kind: Share["kind"];
  target: string;
  expires: number;
}

async function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  let resp: Response;
  try {
    resp = await fetch(`/api/v1${path}`, {
      method,
      headers: body === undefined ? undefined : { "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new Error("CastBuddy does not answer. Is it still running?");
  }
  if (!resp.ok) {
    throw new Error((await resp.text().catch(() => "")) || `HTTP error ${resp.status}`);
  }
  return resp.status === 204 ? (undefined as T) : ((await resp.json()) as T);
}

const id = encodeURIComponent;

export const api = {
  status: () => req<StatusReply>("GET", "/status"),
  restartMediamtx: () => req<void>("POST", "/mediamtx/restart"),
  sources: () => req<SourcesReply>("GET", "/sources"),
  vlcCommand: () => req<VlcReply>("GET", "/sources/vlc"),
  // ---- destinations ----
  createDestination: (input: DestinationInput) => req<Destination>("POST", "/destinations", input),
  updateDestination: (d: string, input: DestinationInput) => req<Destination>("PUT", `/destinations/${id(d)}`, input),
  enableDestination: (d: string) => req<Destination>("POST", `/destinations/${id(d)}/enable`),
  disableDestination: (d: string) => req<Destination>("POST", `/destinations/${id(d)}/disable`),
  deleteDestination: (d: string) => req<void>("DELETE", `/destinations/${id(d)}`),
  // ---- stream keys ----
  publishKeys: () => req<PublishKey[]>("GET", "/publish-keys"),
  createPublishKey: (name: string) => req<PublishKey>("POST", "/publish-keys", { name }),
  enablePublishKey: (k: string) => req<PublishKey>("POST", `/publish-keys/${id(k)}/enable`),
  disablePublishKey: (k: string) => req<PublishKey>("POST", `/publish-keys/${id(k)}/disable`),
  deletePublishKey: (k: string) => req<void>("DELETE", `/publish-keys/${id(k)}`),
  // ---- share links ----
  shares: () => req<Share[]>("GET", "/shares"),
  createShare: (input: ShareInput) => req<Share>("POST", "/shares", input),
  deleteShare: (s: string) => req<void>("DELETE", `/shares/${id(s)}`),
  // ---- built-in player ----
  playerStatus: () => req<PlayerStatus>("GET", "/player/status"),
  playerBrowse: (dir: string) => req<BrowseReply>("GET", `/player/browse?dir=${id(dir)}`),
  playerPlay: (file: string, monitor: boolean) => req<PlayerStatus>("POST", "/player/play", { file, monitor }),
  playerPause: () => req<PlayerStatus>("POST", "/player/pause"),
  playerResume: () => req<PlayerStatus>("POST", "/player/resume"),
  playerSeek: (position: number) => req<PlayerStatus>("POST", "/player/seek", { position }),
  playerStop: () => req<PlayerStatus>("POST", "/player/stop"),
  playerMonitor: (monitor: boolean) => req<PlayerStatus>("POST", "/player/monitor", { monitor }),
};

/**
 * Minimal WHEP client: POST our SDP offer to the daemon's preview proxy.
 * `show` can be called before this returns, and after the viewer lost interest.
 */
export async function whepPlay(path: string, show: (stream: MediaStream) => void): Promise<RTCPeerConnection> {
  const pc = new RTCPeerConnection({ iceServers: [] });
  try {
    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" });
    pc.ontrack = (ev) => show(ev.streams[0]);
    await pc.setLocalDescription(await pc.createOffer());
    // The offer has to contain every candidate: MediaMTX gets it in one piece.
    await new Promise<void>((resolve) => {
      const done = () => pc.iceGatheringState === "complete" && resolve();
      pc.addEventListener("icegatheringstatechange", done);
      window.setTimeout(resolve, 2000);
      done();
    });
    const resp = await fetch(`/api/v1/preview/${path}`, {
      method: "POST",
      headers: { "content-type": "application/sdp" },
      body: pc.localDescription?.sdp ?? "",
    });
    if (!resp.ok) throw new Error(`WebRTC is not available (${resp.status})`);
    await pc.setRemoteDescription({ type: "answer", sdp: await resp.text() });
    return pc;
  } catch (e) {
    pc.close();
    throw e;
  }
}
