use std::net::IpAddr;
use std::path::Path;

use anyhow::Context;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};

/// The two paths this machine publishes to: OBS & co. and the built-in player.
pub const INGEST_PATH: &str = "ingest";
pub const PLAYER_PATH: &str = "player";
/// Port of MediaMTX's encrypted RTMP listener.
pub const RTMPS_PORT: u16 = 1936;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub mediamtx: MediaMtxConfig,
    #[serde(default)]
    pub destinations: Vec<Destination>,
    /// Publish (stream) keys: external publishers (OBS etc.) with a key may
    /// push to their dedicated MediaMTX path from anywhere.
    #[serde(default)]
    pub publish_keys: Vec<PublishKey>,
    /// Share links (live watch pages, file/folder downloads) served on the
    /// public listener.
    #[serde(default)]
    pub shares: Vec<Share>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Bind address for the dashboard/API. Keep on 127.0.0.1 unless you
    /// know what you're doing (no auth on the API yet).
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Built dashboard assets (web/dist).
    #[serde(default = "default_web_dist")]
    pub web_dist: String,
    #[serde(default = "default_ffmpeg")]
    pub ffmpeg: String,
    #[serde(default = "default_mpv")]
    pub mpv: String,
    /// Root directory the dashboard's file browser is confined to.
    /// Relative paths in play requests resolve against this too.
    #[serde(default = "default_media_dir")]
    pub media_dir: String,
    /// Public listener for share links (live watch pages + file downloads).
    /// Separate from the dashboard so the admin API can stay on 127.0.0.1
    /// while shares are reachable from your LAN / the internet.
    #[serde(default = "default_public_bind")]
    pub public_bind: String,
    #[serde(default = "default_public_port")]
    pub public_port: u16,
    /// Rewrite share links shown in the dashboard with this base URL instead
    /// of the hostname you browse the dashboard from. For reverse-proxy
    /// setups (Caddy, Tailscale Serve): "example.com",
    /// "https://example.com", "https://example.com:8443", ...
    /// Scheme defaults to http:// when omitted.
    #[serde(default, rename = "public-url", alias = "public_url")]
    pub public_url: String,
    /// Reverse proxies on *other* machines or in other containers whose
    /// `X-Forwarded-For` header may be believed: addresses or networks like
    /// "172.18.0.0/16". A proxy on this machine is always trusted. Without an
    /// entry, all visitors behind such a proxy look like one single visitor.
    #[serde(default, rename = "trusted-proxies", alias = "trusted_proxies")]
    pub trusted_proxies: Vec<String>,
    /// Whether `public_url` is used for generated links. Off = links derive
    /// from the dashboard's hostname and `public_port` (previous behavior).
    /// Accepts `true`/`false` and `yes`/`no`.
    #[serde(
        default,
        rename = "public-url-enabled",
        alias = "public_url_enabled",
        deserialize_with = "deserialize_bool_ish"
    )]
    pub public_url_enabled: bool,
    /// Write the access log: request lines with client IPs, share
    /// allow/deny, stream start/end, MediaMTX console output. Set `false`
    /// to record nothing about who connected (GDPR: no viewer IPs anywhere,
    /// so no notice is needed on that account). Rate limiting and every
    /// access rule stay fully active either way - only the records are
    /// gone. Accepts `true`/`false` and `yes`/`no`; applied at startup.
    #[serde(
        default = "default_true",
        rename = "enable-logging",
        alias = "enable_logging",
        deserialize_with = "deserialize_bool_ish"
    )]
    pub enable_logging: bool,
    /// Delete log files in `logs/` after this many days; 0 keeps them.
    #[serde(
        default = "default_log_retention",
        rename = "log-retention-days",
        alias = "log_retention_days"
    )]
    pub log_retention_days: usize,
}

/// Booleans as `true`/`false` (TOML) or `yes`/`no`/`on`/`off` (strings) -
/// the config docs promise `public-url-enabled = yes`, so honor it.
fn deserialize_bool_ish<'de, D>(d: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct BoolIsh;
    impl<'de> serde::de::Visitor<'de> for BoolIsh {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a boolean: true/false or yes/no")
        }
        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<bool, E> {
            Ok(v)
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<bool, E> {
            match v.trim().to_ascii_lowercase().as_str() {
                "yes" | "true" | "on" => Ok(true),
                "no" | "false" | "off" => Ok(false),
                other => Err(E::custom(format!(
                    "expected yes/no (or true/false), got {other:?}"
                ))),
            }
        }
    }
    d.deserialize_any(BoolIsh)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaMtxConfig {
    /// "external": CastBuddy talks to an already-running MediaMTX (e.g. Docker).
    /// "managed":  CastBuddy spawns the mediamtx binary itself with a generated config.
    #[serde(default)]
    pub mode: MediaMtxMode,
    #[serde(default = "default_api_url")]
    /// API URL CastBuddy calls. In managed mode the generated config binds
    /// MediaMTX's API to this URL's host:port, so overriding it stays
    /// consistent (default: http://127.0.0.1:9997).
    pub api_url: String,
    #[serde(default = "default_rtmp_url")]
    pub rtmp_url: String,
    #[serde(default = "default_webrtc_url")]
    pub webrtc_url: String,
    #[serde(default = "default_hls_url")]
    pub hls_url: String,
    /// Only used in managed mode.
    #[serde(default = "default_mediamtx_binary")]
    pub binary: String,
    #[serde(default = "default_mediamtx_config_path")]
    pub config_path: String,
    /// PEM certificate/key enabling RTMPS (rtmps:// :1936). Both must be set.
    /// RTMP (:1935) keeps working alongside ("optional" encryption).
    #[serde(default)]
    pub tls_cert: String,
    #[serde(default)]
    pub tls_key: String,
    /// Bind host for the RTMPS listener (:1936; only used when tls_cert +
    /// tls_key are set). Empty = same host as `rtmp_bind`. Set "0.0.0.0" to
    /// accept guest publishers over the internet; cleartext :1935 is then
    /// pinned to loopback, so non-localhost ingests MUST be RTMPS.
    #[serde(default)]
    pub rtmps_bind: String,
    /// Strict publishing: only `ingest`, `player` and stream-key paths exist;
    /// unknown path names are refused (no wildcard publishing).
    #[serde(default)]
    pub strict: bool,
    /// Bind host for the cleartext RTMP listener (managed mode). Loopback by
    /// default so nothing is LAN/internet reachable unless you opt in. Note:
    /// when the RTMPS listener is exposed (`rtmps_bind` non-loopback) this is
    /// forced to loopback anyway - unencrypted ingests never leave the box.
    #[serde(default = "default_loopback")]
    pub rtmp_bind: String,
    /// Bind host for the HLS listener (managed mode). Loopback by default;
    /// the dashboard preview and share proxy reach it locally.
    #[serde(default = "default_loopback")]
    pub hls_bind: String,
    /// Bind host for the WebRTC HTTP listener *and* its ICE/UDP mux (:8189,
    /// `webrtcLocalUDPAddress`) in managed mode. Loopback by default - the
    /// dashboard preview only ever runs on the same machine (the dashboard
    /// itself is loopback-only), so loopback ICE is sufficient.
    #[serde(default = "default_loopback")]
    pub webrtc_bind: String,
    /// Hostname shown in generated publisher URLs. Empty = derive from rtmp_url.
    #[serde(default)]
    pub public_host: String,
    /// Who may publish to `ingest`/`player` and watch without a key, besides
    /// this machine: addresses or networks. Empty = the private LAN ranges -
    /// or nobody while RTMPS is reachable from outside (`rtmps_bind`), because
    /// routers and Docker can make strangers look like LAN devices.
    #[serde(default)]
    pub trusted_networks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MediaMtxMode {
    External,
    /// The default: the daemon spawns and supervises MediaMTX itself, so a
    /// fresh `castbuddy.toml` (quick start: `cargo run`) streams out of the
    /// box. External mode is an explicit opt-in (Docker / pre-running MTX).
    #[default]
    Managed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Destination {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Base RTMP URL, e.g. rtmp://a.rtmp.youtube.com/live2
    pub url: String,
    /// Stream key appended to the URL. Leave empty if the key is already in the URL.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub enabled: bool,
    /// rtmps:// only: send even if the server cannot prove who it is. For
    /// one's own server with a self-signed certificate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accept_any_certificate: bool,
}

impl Destination {
    /// URL + key joined the way RTMP services expect.
    pub fn target_url(&self) -> String {
        let base = self.url.trim_end_matches('/');
        if self.key.trim().is_empty() {
            base.to_string()
        } else {
            format!("{}/{}", base, self.key.trim_start_matches('/'))
        }
    }
}

/// A credential letting an external publisher (OBS, ffmpeg, ...) push to a
/// dedicated MediaMTX path from anywhere. `key` is 256 bits of CSPRNG
/// entropy; MediaMTX only ever sees its SHA-256 hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishKey {
    /// Slug; doubles as the RTMP username (shows up in mediamtx logs).
    pub id: String,
    pub name: String,
    /// MediaMTX path this key may publish to.
    pub path: String,
    /// The secret, 52-char base32. Shown in the dashboard (local-only API).
    pub key: String,
    /// Unix seconds.
    pub created: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

fn default_log_retention() -> usize {
    30
}

fn default_loopback() -> String {
    "127.0.0.1".to_string()
}

fn default_public_bind() -> String {
    "127.0.0.1".into()
}

fn default_public_port() -> u16 {
    49989
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// An unguessable share link: a live watch page or a file/folder download,
/// served on the public listener. The `id` is the secret URL segment -
/// treat a link like a password.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Share {
    /// 128 bits of CSPRNG entropy, Crockford base32 - the secret URL part.
    pub id: String,
    pub name: String,
    /// "live" = watch page for a MediaMTX path; "file"/"folder" = downloads
    /// under `server.media_dir`.
    pub kind: String,
    /// MediaMTX path (live) or media_dir-relative path (file/folder).
    pub target: String,
    /// Unix seconds; 0 = never expires.
    #[serde(default)]
    pub expires: u64,
    /// Unix seconds.
    pub created: u64,
}

impl Share {
    pub fn is_expired(&self) -> bool {
        self.expires != 0 && self.expires <= unix_now()
    }

    /// URL path this share is served under (on the public listener).
    pub fn url_path(&self) -> String {
        match self.kind.as_str() {
            "live" => format!("/watch/{}", self.id),
            _ => format!("/d/{}", self.id),
        }
    }
}

impl MediaMtxConfig {
    pub fn tls_enabled(&self) -> bool {
        !self.tls_cert.trim().is_empty() && !self.tls_key.trim().is_empty()
    }

    /// Effective RTMPS bind host; falls back to `rtmp_bind` when unset.
    pub fn rtmps_bind(&self) -> &str {
        let s = self.rtmps_bind.trim();
        if s.is_empty() {
            self.rtmp_bind.trim()
        } else {
            s
        }
    }

    pub fn rtmp_port(&self) -> u16 {
        host_port(&self.rtmp_url, 1935).1
    }

    /// True when RTMPS would listen on a non-loopback address - i.e. remote
    /// publishers are invited. Cleartext :1935 is then pinned to loopback so
    /// no unencrypted ingest can leave this machine.
    pub fn rtmps_public(&self) -> bool {
        self.tls_enabled() && !is_loopback(self.rtmps_bind())
    }

    /// Where cleartext RTMP listens in managed mode: on this machine only as
    /// soon as others can come in through RTMPS.
    pub fn plain_rtmp_bind(&self) -> &str {
        if self.rtmps_public() {
            "127.0.0.1"
        } else {
            &self.rtmp_bind
        }
    }

    /// Cleartext ingest URL for software running on this machine: the OBS/VLC
    /// hints, the player and the relays.
    pub fn local_ingest_url(&self) -> String {
        self.local_url("rtmp", &self.rtmp_url, self.plain_rtmp_bind(), 1935)
    }

    pub fn local_hls_url(&self) -> String {
        self.local_url(
            web_scheme(&self.hls_bind),
            &self.hls_url,
            &self.hls_bind,
            8888,
        )
    }

    pub fn local_webrtc_url(&self) -> String {
        let scheme = web_scheme(&self.webrtc_bind);
        self.local_url(scheme, &self.webrtc_url, &self.webrtc_bind, 8889)
    }

    /// The URL under which this machine reaches one of MediaMTX's listeners.
    /// In managed mode the bind address decides: a listener on 192.168.1.5
    /// does not answer on 127.0.0.1.
    fn local_url(&self, scheme: &str, url: &str, bind: &str, default_port: u16) -> String {
        if self.mode == MediaMtxMode::External {
            return url.trim().trim_end_matches('/').to_string();
        }
        let host = match bind.trim().trim_matches(['[', ']']) {
            "0.0.0.0" | "::" => "127.0.0.1",
            host => host,
        };
        let port = host_port(url, default_port).1;
        format!("{scheme}://{}", join_host_port(host, port))
    }

    /// Certificate and key of MediaMTX's web ports (managed mode), see
    /// `local_tls`.
    pub fn web_tls_files(&self) -> [String; 2] {
        [".crt", ".key"].map(|ending| format!("{}{ending}", self.config_path))
    }

    /// Addresses of this machine that MediaMTX is bound to. What CastBuddy
    /// itself connects from is then one of them instead of 127.0.0.1.
    pub fn own_addresses(&self) -> std::collections::BTreeSet<IpAddr> {
        [self.plain_rtmp_bind(), &self.hls_bind, &self.webrtc_bind]
            .iter()
            .filter_map(|bind| bind.trim().trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
            .collect()
    }

    /// The listener stream keys are meant for: RTMPS if there is one.
    fn guest_bind(&self) -> &str {
        if self.tls_enabled() {
            self.rtmps_bind()
        } else {
            &self.rtmp_bind
        }
    }

    /// From where a stream key can be used: "local", "network" or "internet";
    /// "unknown" if somebody else configured MediaMTX.
    pub fn guest_reach(&self) -> &'static str {
        match (self.mode, is_loopback(self.guest_bind())) {
            (MediaMtxMode::External, _) => "unknown",
            (_, true) => "local",
            (_, false) if self.tls_enabled() => "internet",
            _ => "network",
        }
    }

    /// Base URL publishers should use (`rtmp[s]://host:port`), honoring TLS
    /// and the configured public hostname. `fallback_host` (e.g. the hostname
    /// of `public-url`) is used when `public_host` is empty, then this
    /// machine's LAN address if the listener is open to the LAN, then the
    /// host embedded in `rtmp_url`.
    pub fn public_rtmp_url(&self, fallback_host: Option<&str>) -> String {
        let host = match (self.public_host.trim(), fallback_host) {
            ("", Some(host)) => host.to_string(),
            ("", None) if !is_loopback(self.guest_bind()) => reachable_host(self.guest_bind())
                .unwrap_or_else(|| host_port(&self.rtmp_url, 1935).0),
            ("", None) => host_port(&self.rtmp_url, 1935).0,
            (host, _) => host.to_string(),
        };
        if self.tls_enabled() {
            format!("rtmps://{}", join_host_port(&host, RTMPS_PORT))
        } else {
            format!("rtmp://{}", join_host_port(&host, self.rtmp_port()))
        }
    }
}

/// Host and port of one of the MediaMTX URLs. Falls back to loopback and the
/// protocol's usual port, so a half-written URL can never bind a listener to
/// something the operator did not type.
pub fn host_port(url: &str, default_port: u16) -> (String, u16) {
    let parsed = url.trim().parse::<reqwest::Url>().ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .filter(|h| !h.is_empty());
    (
        host.unwrap_or("127.0.0.1").to_string(),
        parsed
            .as_ref()
            .and_then(|u| u.port())
            .unwrap_or(default_port),
    )
}

/// `host:port`, with the brackets IPv6 addresses need.
pub fn join_host_port(host: &str, port: u16) -> String {
    match host.trim() {
        // An empty host would mean "every interface" to MediaMTX.
        "" => format!("127.0.0.1:{port}"),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]:{port}"),
        h => format!("{h}:{port}"),
    }
}

pub fn is_loopback(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// How to talk to one of MediaMTX's web ports in managed mode.
fn web_scheme(bind: &str) -> &'static str {
    if crate::local_tls::covers(bind) {
        "https"
    } else {
        "http"
    }
}

/// The name under which others reach a listener bound to `bind`.
pub fn reachable_host(bind: &str) -> Option<String> {
    let unspecified = bind
        .trim()
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_unspecified());
    match unspecified {
        true => crate::platform::lan_ip().map(|ip| ip.to_string()),
        false if is_loopback(bind) => Some("127.0.0.1".into()),
        false => Some(bind.trim().to_string()),
    }
}

/// A network ("192.168.0.0/16") or a single address ("192.168.1.5").
pub fn parse_network(s: &str) -> Option<IpNet> {
    let s = s.trim();
    s.parse::<IpNet>()
        .ok()
        .or_else(|| s.parse::<IpAddr>().ok().map(IpNet::from))
}

fn default_bind() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    8080
}
fn default_web_dist() -> String {
    "web/dist".into()
}
fn default_ffmpeg() -> String {
    "ffmpeg".into()
}
fn default_mpv() -> String {
    "mpv".into()
}
fn default_media_dir() -> String {
    ".".into()
}
fn default_api_url() -> String {
    "http://127.0.0.1:9997".into()
}
fn default_rtmp_url() -> String {
    "rtmp://127.0.0.1:1935".into()
}
fn default_webrtc_url() -> String {
    "http://127.0.0.1:8889".into()
}
fn default_hls_url() -> String {
    "http://127.0.0.1:8888".into()
}
fn default_mediamtx_binary() -> String {
    "mediamtx".into()
}
fn default_mediamtx_config_path() -> String {
    "mediamtx.generated.yml".into()
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            port: default_port(),
            web_dist: default_web_dist(),
            ffmpeg: default_ffmpeg(),
            mpv: default_mpv(),
            media_dir: default_media_dir(),
            public_bind: default_public_bind(),
            public_port: default_public_port(),
            public_url: String::new(),
            trusted_proxies: Vec::new(),
            public_url_enabled: false,
            enable_logging: true,
            log_retention_days: default_log_retention(),
        }
    }
}

impl ServerConfig {
    /// Resolved base URL for share links generated in the dashboard, e.g.
    /// `http://example.com` when `public-url-enabled = true` and
    /// `public-url = "example.com"`. Returns `None` when the override
    /// is off or empty - callers then fall back to the dashboard's own
    /// hostname plus `public_port` (previous behavior).
    ///
    /// A scheme is optional in the config value; bare hostnames get `http://`
    /// (the usual reverse-proxy-on-80/443 setup). Include `:port` yourself
    /// for anything non-standard.
    pub fn public_base_url(&self) -> Option<String> {
        if !self.public_url_enabled {
            return None;
        }
        let raw = self.public_url.trim().trim_end_matches('/');
        if raw.is_empty() {
            return None;
        }
        if raw.contains("://") {
            Some(raw.to_string())
        } else {
            Some(format!("http://{raw}"))
        }
    }

    /// Base URL for share links: `public-url`, or the address this machine has
    /// in the local network if the share server is open to it, or this machine
    /// itself. None = unknown (inside a container); the browser's own idea of
    /// the host is the best guess then.
    pub fn share_base_url(&self) -> Option<String> {
        self.public_base_url().or_else(|| {
            let host = reachable_host(&self.public_bind)?;
            Some(format!(
                "http://{}",
                join_host_port(&host, self.public_port)
            ))
        })
    }

    /// True if share links only work on this machine so far.
    pub fn shares_local_only(&self) -> bool {
        self.public_base_url().is_none() && is_loopback(&self.public_bind)
    }

    /// Hostname inside `public_url` (scheme, port and path stripped), if
    /// configured. Used as the default host for generated publisher URLs so
    /// one `public-url` setting drives both share links and stream keys.
    pub fn public_url_hostname(&self) -> Option<String> {
        self.public_base_url()?
            .parse::<reqwest::Url>()
            .ok()?
            .host_str()
            .map(str::to_string)
    }
}

impl Default for MediaMtxConfig {
    fn default() -> Self {
        Self {
            mode: MediaMtxMode::default(),
            api_url: default_api_url(),
            rtmp_url: default_rtmp_url(),
            webrtc_url: default_webrtc_url(),
            hls_url: default_hls_url(),
            binary: default_mediamtx_binary(),
            config_path: default_mediamtx_config_path(),
            tls_cert: String::new(),
            tls_key: String::new(),
            rtmps_bind: String::new(),
            strict: false,
            rtmp_bind: default_loopback(),
            hls_bind: default_loopback(),
            webrtc_bind: default_loopback(),
            public_host: String::new(),
            trusted_networks: Vec::new(),
        }
    }
}

/// TOML booleans are strictly `true`/`false`, so a bare
/// `public-url-enabled = yes` fails at the parser level. Rewrite bare
/// yes/no/on/off values to quoted strings before parsing (the field's
/// `deserialize_bool_ish` accepts them); leaves everything else untouched.
fn expand_bare_bools(text: &str) -> String {
    const KEYS: [&str; 4] = [
        "public-url-enabled",
        "public_url_enabled",
        "enable-logging",
        "enable_logging",
    ];
    text.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if !KEYS.iter().any(|k| trimmed.starts_with(k)) {
                return line.to_string();
            }
            let Some(eq) = line.find('=') else {
                return line.to_string();
            };
            let (before, after) = line.split_at(eq + 1);
            let rest = after;
            let lead = rest.len() - rest.trim_start().len();
            let value = rest.trim_start();
            // First token only, so trailing comments don't get in the way.
            let token_len = value
                .find(|c: char| c.is_whitespace())
                .unwrap_or(value.len());
            let token = &value[..token_len];
            let bare = matches!(
                token.to_ascii_lowercase().as_str(),
                "yes" | "no" | "on" | "off"
            );
            if bare {
                format!(
                    "{before}{ws}\"{token}\"{tail}",
                    ws = &rest[..lead],
                    tail = &value[token_len..]
                )
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The file a first run starts with: every setting, its default and what it
/// is for.
const EXAMPLE: &str = include_str!("../../../castbuddy.example.toml");

impl Config {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(&expand_bare_bools(text))?)
    }

    /// Load the config, or create a commented one with the defaults on first
    /// run. Also returns the text on disk, which later tells hand edits apart
    /// from our own writes.
    pub fn load_or_create(path: &Path) -> anyhow::Result<(Self, String)> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg = Self::parse(&text)
                    .with_context(|| format!("{} is not valid", path.display()))?;
                Ok((cfg, text))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                crate::files::write_private(path, EXAMPLE)
                    .with_context(|| format!("creating {}", path.display()))?;
                Ok((Self::parse(EXAMPLE)?, EXAMPLE.to_string()))
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn to_text(&self) -> anyhow::Result<String> {
        toml::to_string_pretty(self).context("serializing config")
    }

    /// `text` with this config's destinations, stream keys and share links -
    /// all the dashboard ever changes. Everything else in the file stays
    /// exactly as it was written by hand, comments included.
    pub fn merged_into(&self, text: &str) -> anyhow::Result<String> {
        #[derive(Serialize)]
        struct Lists<'a> {
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            destinations: &'a [Destination],
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            publish_keys: &'a [PublishKey],
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            shares: &'a [Share],
        }
        let lists = toml::to_string_pretty(&Lists {
            destinations: &self.destinations,
            publish_keys: &self.publish_keys,
            shares: &self.shares,
        })?;
        let mut file: toml_edit::DocumentMut = expand_bare_bools(text).parse()?;
        for list in ["destinations", "publish_keys", "shares"] {
            file.remove(list);
        }
        // `[[list]]` headers start from the top level wherever they are, so
        // the end of the file is always the right place for them.
        let mut merged = format!("{}\n\n{lists}", file.to_string().trim_end());
        if text.contains("\r\n") {
            // Written on Windows: keep its line endings as well.
            merged = merged.replace('\n', "\r\n");
        }
        // Should the two ever disagree, the config wins over the comments.
        match Self::parse(&merged).and_then(|c| c.to_text()) {
            Ok(again) if again == self.to_text()? => Ok(merged),
            _ => self.to_text(),
        }
    }

    /// Things in the file that will not do what the operator expects. None of
    /// them is fatal; a value that makes no sense never widens access.
    pub fn problems(&self, text: &str) -> Vec<String> {
        let mut out = unknown_settings(text);
        for (name, list) in [
            ("[server] trusted-proxies", &self.server.trusted_proxies),
            (
                "[mediamtx] trusted_networks",
                &self.mediamtx.trusted_networks,
            ),
        ] {
            for bad in list.iter().filter(|s| parse_network(s).is_none()) {
                out.push(format!(
                    "{name}: {bad:?} is not an address or network and is ignored"
                ));
            }
        }
        for (name, url, scheme) in [
            ("api_url", &self.mediamtx.api_url, "http"),
            ("hls_url", &self.mediamtx.hls_url, "http"),
            ("webrtc_url", &self.mediamtx.webrtc_url, "http"),
            ("rtmp_url", &self.mediamtx.rtmp_url, "rtmp"),
        ] {
            let ok = url.trim().parse::<reqwest::Url>().is_ok_and(|u| {
                matches!(u.scheme().strip_prefix(scheme), Some("" | "s")) && u.host_str().is_some()
            });
            if !ok {
                out.push(format!(
                    "[mediamtx] {name}: {url:?} is not a {scheme}:// URL"
                ));
            }
        }
        if self.mediamtx.tls_cert.trim().is_empty() != self.mediamtx.tls_key.trim().is_empty() {
            out.push("[mediamtx] RTMPS stays off: tls_cert and tls_key must both be set".into());
        }
        if !self.server.public_url.trim().is_empty() && !self.server.public_url_enabled {
            out.push("[server] public-url is set but public-url-enabled is not true".into());
        }
        out
    }
}

/// Settings the daemon does not know, almost always a typo. Worth a warning:
/// `stict = true` would otherwise silently leave strict mode off.
fn unknown_settings(text: &str) -> Vec<String> {
    let (Ok(file), Ok(known)) = (
        expand_bare_bools(text).parse::<toml::Table>(),
        toml::Table::try_from(Config::default()),
    ) else {
        return Vec::new();
    };
    let norm = |k: &str| k.replace('-', "_");
    let has = |table: &toml::Table, key: &str| table.keys().any(|k| norm(k) == norm(key));
    let mut out = Vec::new();
    for (section, value) in &file {
        if !has(&known, section) {
            out.push(format!("unknown section or setting `{section}` is ignored"));
        } else if let (Some(have), Some(toml::Value::Table(want))) =
            (value.as_table(), known.get(section))
        {
            for key in have.keys().filter(|k| !has(want, k)) {
                out.push(format!("[{section}] unknown setting `{key}` is ignored"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_logging_defaults_on_and_honors_false() {
        // Opt-out, not opt-in: an absent key must keep logging enabled.
        assert!(ServerConfig::default().enable_logging);

        let cfg: Config = toml::from_str("[server]\nenable-logging = false").unwrap();
        assert!(!cfg.server.enable_logging);

        // The snake_case alias and yes/no strings work like public-url-enabled.
        let cfg: Config = toml::from_str("[server]\nenable_logging = \"no\"").unwrap();
        assert!(!cfg.server.enable_logging);
        let cfg: Config = toml::from_str("[server]\nenable-logging = \"yes\"").unwrap();
        assert!(cfg.server.enable_logging);

        // Bare TOML-invalid yes/no are rewritten before parsing, like
        // public-url-enabled: the README documents "or yes/no".
        let cfg: Config =
            toml::from_str(&expand_bare_bools("[server]\nenable-logging = no\n")).unwrap();
        assert!(!cfg.server.enable_logging);
        let cfg: Config = toml::from_str(&expand_bare_bools(
            "[server]\nenable_logging = yes # comment\n",
        ))
        .unwrap();
        assert!(cfg.server.enable_logging);
        // Unrelated keys are left strictly alone.
        let cfg: Config = toml::from_str(&expand_bare_bools("[server]\nport = 8081\n")).unwrap();
        assert_eq!(cfg.server.port, 8081);
    }

    #[test]
    fn fresh_defaults_stream_out_of_the_box() {
        // The README quick start is `cargo run` + point OBS at localhost:1935;
        // that only works if a first-run config defaults to managed mode
        // (the daemon spawns MediaMTX itself).
        assert_eq!(MediaMtxConfig::default().mode, MediaMtxMode::Managed);
        let cfg: Config = toml::from_str("[server]\nport = 8081").unwrap();
        assert_eq!(cfg.mediamtx.mode, MediaMtxMode::Managed);
        // Explicit external stays external (Docker / pre-running MediaMTX).
        let cfg: Config = toml::from_str("[mediamtx]\nmode = \"external\"").unwrap();
        assert_eq!(cfg.mediamtx.mode, MediaMtxMode::External);
    }

    #[test]
    fn urls_are_split_without_guessing_wider_binds() {
        assert_eq!(
            host_port("http://127.0.0.1:9997", 9997),
            ("127.0.0.1".into(), 9997)
        );
        assert_eq!(
            host_port("https://10.0.0.4/", 9997),
            ("10.0.0.4".into(), 9997)
        );
        assert_eq!(
            host_port("http://user:pw@[::1]:9998", 9997),
            ("[::1]".into(), 9998)
        );
        assert_eq!(
            host_port("rtmp://stream.lan:2935/x", 1935),
            ("stream.lan".into(), 2935)
        );
        assert_eq!(host_port("", 1935), ("127.0.0.1".into(), 1935));
        assert_eq!(host_port("nonsense", 1935), ("127.0.0.1".into(), 1935));

        assert_eq!(join_host_port("0.0.0.0", 1935), "0.0.0.0:1935");
        assert_eq!(join_host_port("::", 1935), "[::]:1935");
        assert_eq!(join_host_port("[::1]", 1935), "[::1]:1935");
        // MediaMTX reads ":1935" as "all interfaces" - never by accident.
        assert_eq!(join_host_port(" ", 1935), "127.0.0.1:1935");

        for host in ["127.0.0.1", "127.8.9.1", "localhost", "::1", "[::1]", ""] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "192.168.1.2", "example.com"] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn publisher_urls_follow_ports_and_tls() {
        let mut mt = MediaMtxConfig {
            rtmp_url: "rtmp://127.0.0.1:2935".into(),
            ..Default::default()
        };
        assert_eq!(mt.public_rtmp_url(None), "rtmp://127.0.0.1:2935");
        assert_eq!(
            mt.public_rtmp_url(Some("example.com")),
            "rtmp://example.com:2935"
        );
        mt.public_host = "stream.example.com".into();
        (mt.tls_cert, mt.tls_key) = ("c.pem".into(), "k.pem".into());
        assert_eq!(
            mt.public_rtmp_url(Some("example.com")),
            "rtmps://stream.example.com:1936"
        );
        // Exposed RTMPS pins the cleartext port to loopback.
        mt.rtmp_bind = "192.168.1.2".into();
        mt.rtmps_bind = "127.0.0.1".into();
        assert_eq!(mt.local_ingest_url(), "rtmp://192.168.1.2:2935");
        mt.rtmps_bind = "0.0.0.0".into();
        assert_eq!(mt.local_ingest_url(), "rtmp://127.0.0.1:2935");
    }

    #[test]
    fn this_machine_uses_the_address_mediamtx_listens_on() {
        let mt = |toml: &str| {
            Config::parse(&format!("[mediamtx]\n{toml}"))
                .unwrap()
                .mediamtx
        };
        for (bind, host) in [
            ("127.0.0.1", "127.0.0.1"),
            ("0.0.0.0", "127.0.0.1"),
            ("::", "127.0.0.1"),
            ("", "127.0.0.1"),
            ("::1", "[::1]"),
            ("100.101.1.2", "100.101.1.2"),
        ] {
            // Opened to others, the web ports speak plain HTTP.
            let web = match bind {
                "0.0.0.0" | "::" | "100.101.1.2" => "http",
                _ => "https",
            };
            let mt = mt(&format!(
                "hls_url = \"http://127.0.0.1:18888/\"\nrtmp_bind = {bind:?}\nhls_bind = {bind:?}\nwebrtc_bind = {bind:?}"
            ));
            assert_eq!(mt.local_ingest_url(), format!("rtmp://{host}:1935"));
            assert_eq!(mt.local_hls_url(), format!("{web}://{host}:18888"));
            assert_eq!(mt.local_webrtc_url(), format!("{web}://{host}:8889"));
            let own: Vec<String> = mt.own_addresses().iter().map(IpAddr::to_string).collect();
            assert_eq!(
                own.first().is_some_and(|ip| ip == bind),
                bind.starts_with("100")
            );
        }
        // Somebody else's MediaMTX is where the URL says.
        let external = mt("mode = \"external\"\nhls_url = \"https://mtx:8888/\"");
        assert_eq!(external.local_hls_url(), "https://mtx:8888");
    }

    #[test]
    fn a_config_survives_the_round_trip() {
        let text = "[server]\nport = 8081\ntrusted-proxies = [\"172.18.0.0/16\"]\n\
                    log_retention_days = 7\n[mediamtx]\nstrict = true\n";
        let cfg = Config::parse(text).unwrap();
        assert!(cfg.problems(text).is_empty(), "{:?}", cfg.problems(text));
        let saved = cfg.to_text().unwrap();
        let again = Config::parse(&saved).unwrap();
        assert!(
            again.problems(&saved).is_empty(),
            "{:?}",
            again.problems(&saved)
        );
        assert_eq!(again.server.trusted_proxies, ["172.18.0.0/16"]);
        assert_eq!(
            (again.server.port, again.server.log_retention_days),
            (8081, 7)
        );
        assert!(again.mediamtx.strict);
    }

    #[test]
    fn saving_keeps_what_was_written_by_hand() {
        let mut cfg = Config::parse(EXAMPLE).unwrap();
        cfg.shares.push(Share {
            id: "K7".into(),
            name: "a \"b\" # c".into(),
            kind: "live".into(),
            target: "ingest".into(),
            expires: 0,
            created: 1,
        });
        let unix = EXAMPLE.replace("\r\n", "\n");
        for example in [unix.replace('\n', "\r\n"), unix] {
            let once = cfg.merged_into(&example).unwrap();
            assert!(
                once.starts_with(example.trim_end()),
                "comments and settings are untouched"
            );
            assert_eq!(
                once.matches('\n').count() - once.matches("\r\n").count(),
                if example.contains('\r') {
                    0
                } else {
                    once.lines().count()
                },
                "line endings are not mixed"
            );
            assert_eq!(Config::parse(&once).unwrap().shares[0].name, "a \"b\" # c");
        }

        // Settings below the lists, other spellings, yes/no: all survive.
        let by_hand = "# mine\n[[shares]]\nid = \"old\"\nname = \"o\"\nkind = \"live\"\ntarget = \"x\"\ncreated = 1\n\
                       \n[server]\nport = 81 # not 80\npublic_url = \"a.example\"\npublic-url-enabled = yes\n";
        let mut cfg = Config::parse(by_hand).unwrap();
        cfg.shares.clear();
        cfg.destinations.push(Destination {
            id: "yt".into(),
            name: "YT".into(),
            url: "rtmp://a/b".into(),
            key: "k".into(),
            enabled: true,
            accept_any_certificate: false,
        });
        let text = cfg.merged_into(by_hand).unwrap();
        assert!(
            text.contains("port = 81 # not 80") && text.contains("public_url = \"a.example\""),
            "{text}"
        );
        let again = Config::parse(&text).unwrap();
        assert!(again.shares.is_empty() && again.server.public_url_enabled);
        assert_eq!(
            (again.server.port, again.destinations[0].id.as_str()),
            (81, "yt")
        );
        assert_eq!(
            cfg.merged_into(&text).unwrap(),
            text,
            "saving twice changes nothing"
        );
    }

    #[test]
    fn guests_get_an_address_that_matches_the_listener() {
        let mt = |toml: &str| {
            Config::parse(&format!("[mediamtx]\n{toml}"))
                .unwrap()
                .mediamtx
        };
        assert_eq!(mt("").guest_reach(), "local");
        assert_eq!(mt("rtmp_bind = \"192.168.1.2\"").guest_reach(), "network");
        assert_eq!(
            mt("rtmp_bind = \"192.168.1.2\"").public_rtmp_url(None),
            "rtmp://192.168.1.2:1935"
        );
        let tls = "tls_cert = \"c\"\ntls_key = \"k\"\n";
        assert_eq!(
            mt(&format!("{tls}rtmps_bind = \"0.0.0.0\"")).guest_reach(),
            "internet"
        );
        // Keys are for RTMPS as soon as it is on, and that one is closed here.
        assert_eq!(
            mt(&format!(
                "{tls}rtmps_bind = \"127.0.0.1\"\nrtmp_bind = \"0.0.0.0\""
            ))
            .guest_reach(),
            "local"
        );
        assert_eq!(mt("mode = \"external\"").guest_reach(), "unknown");

        let host = |url: &str| {
            ServerConfig {
                public_url: url.into(),
                public_url_enabled: true,
                ..Default::default()
            }
            .public_url_hostname()
        };
        assert_eq!(
            host("https://stream.example.com:8443/x").as_deref(),
            Some("stream.example.com")
        );
        assert_eq!(
            host("stream.example.com").as_deref(),
            Some("stream.example.com")
        );
        assert_eq!(
            host("http://[2001:db8::1]:80").as_deref(),
            Some("[2001:db8::1]")
        );
        assert_eq!(host(""), None);
    }

    #[test]
    fn mistakes_are_reported() {
        let text = "[server]\nenable-loging = no\ntrusted_proxies = [\"caddy\"]\n\
                    public-url = \"example.com\"\n[mediamtx]\nstict = true\n\
                    api_url = \"127.0.0.1:9997\"\ntls_cert = \"c.pem\"\n[server2]\n";
        // `enable-loging = no` is not even valid TOML; report the rest.
        assert!(Config::parse(text).is_err());
        let text = text.replace("loging = no", "loging = false");
        let problems = Config::parse(&text).unwrap().problems(&text).join("\n");
        for expected in [
            "enable-loging",
            "caddy",
            "stict",
            "server2",
            "api_url",
            "RTMPS stays off",
            "public-url-enabled",
        ] {
            assert!(
                problems.contains(expected),
                "{expected} missing in:\n{problems}"
            );
        }
    }

    #[test]
    fn the_example_config_is_valid() {
        let cfg = Config::parse(EXAMPLE).unwrap();
        assert_eq!(cfg.problems(EXAMPLE), Vec::<String>::new());
        // Copying the example must not hand out access to anyone, and what it
        // calls the defaults must be the defaults.
        assert!(
            cfg.publish_keys.is_empty() && cfg.shares.is_empty(),
            "example ships live credentials"
        );
        assert_eq!(cfg.to_text().unwrap(), Config::default().to_text().unwrap());
        let docker = include_str!("../../../deploy/castbuddy.docker.toml");
        assert_eq!(
            Config::parse(docker).unwrap().problems(docker),
            Vec::<String>::new()
        );
    }
}
