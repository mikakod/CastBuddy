<div align="center">

<img src="web/public/favicon.svg" alt="" width="88">

<h1>CastBuddy</h1>

<h3>Your own private stream server</h3>

<p>
  Go live from OBS, VLC or any video file and send friends a secret link to watch.<br>
  Runs on your computer · No accounts · Nothing is public unless you open it
</p>

<p>
  <a href="https://github.com/mikakod/CastBuddy/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/mikakod/CastBuddy/ci.yml?branch=main&style=for-the-badge&label=TESTS&labelColor=0e1117" alt="Test status"></a>
  <img src="https://img.shields.io/badge/WINDOWS%20%7C%20LINUX%20%7C%20MACOS%20%7C%20DOCKER-1f6feb?style=for-the-badge" alt="Runs on Windows, Linux, macOS and Docker">
  <a href="LICENSE"><img src="https://img.shields.io/badge/LICENSE-MIT-425975?style=for-the-badge&labelColor=0e1117" alt="MIT license"></a>
</p>

<p>
  <a href="https://github.com/mikakod/CastBuddy/releases/latest"><img src="https://img.shields.io/github/v/release/mikakod/CastBuddy?style=for-the-badge&label=DOWNLOAD&labelColor=0e1117&color=2563b8" alt="Download the latest release" height="32"></a>
  &nbsp;
  <a href="https://ko-fi.com/mikakod"><img src="https://ko-fi.com/img/githubbutton_sm.svg" alt="Support me on Ko-fi" height="32"></a>
</p>

<p>
  <a href="#quick-start">Quick start</a> ·
  <a href="#sharing-beyond-your-computer">Sharing</a> ·
  <a href="#guests-streaming-in">Guests</a> ·
  <a href="#restreaming">Restreaming</a> ·
  <a href="#the-built-in-player">Player</a> ·
  <a href="#docker">Docker</a> ·
  <a href="#settings">Settings</a> ·
  <a href="#security-and-privacy">Security</a> ·
  <a href="#when-something-does-not-work">Help</a> ·
  <a href="#build-it-yourself">Build</a>
</p>

<img src="docs/dashboard.webp" alt="The CastBuddy dashboard: a preview of the running stream, the settings for OBS, the player, share links, stream keys and restreaming to YouTube" width="860">

</div>

---

## What you can do

| | |
| :--- | :--- |
| **Share a live stream** | Create a link and send it. Friends watch in the browser of their computer or phone, or in VLC, a few seconds behind you. |
| **Watch a video together** | The built-in player puts any video file on air. Play, pause and jump around, and everyone sees the same picture. No OBS needed. |
| **Share files and folders** | The same kind of link for one file or a whole folder, to watch in the browser or to download. Interrupted downloads continue where they stopped. |
| **Restream** | Send whatever is live to YouTube, Twitch or any other RTMP(S) server at the same time, without re-encoding. Broken connections come back by themselves. |
| **Let friends go live on your server** | Every guest gets their own stream key, encrypted on the way to you. |
| **Stay in control** | Links can expire. Deleting a link or a key cuts off whoever is using it at that moment. The dashboard only answers on your own computer. |

```mermaid
flowchart LR
    obs["OBS, VLC, ffmpeg"] --> cb
    file["A video file<br>(built-in player)"] --> cb
    guest["Guests with<br>a stream key"] -- encrypted --> cb
    cb(["CastBuddy<br>on your computer"])
    cb --> link["Friends with<br>a secret link"]
    cb --> out["YouTube, Twitch,<br>any RTMP(S) server"]
    cb --> prev["Preview in<br>your dashboard"]
```

CastBuddy is a single program with a dashboard in your browser. It starts and configures the stream server [MediaMTX](https://github.com/bluenviron/mediamtx) for you, restreams with [ffmpeg](https://ffmpeg.org) and plays files with [mpv](https://mpv.io).

---

## Quick start

> [!IMPORTANT]
> Use **0.2.0 or newer**: older versions have security problems, and their live links do not play. As long as 0.2.0 is not among the [releases](https://github.com/mikakod/CastBuddy/releases), [build it yourself](#build-it-yourself), with or without Docker. Coming from an old version? See [what has changed](#updating-from-011-or-older).

### 1. Get CastBuddy

<details open>
<summary><b>Windows</b></summary>

1. Create a folder and put `castbuddy-…-windows-x86_64.exe` from the [latest release](https://github.com/mikakod/CastBuddy/releases/latest) into it.
2. Put these three programs into the same folder:

   | Program | What to take | Needed for |
   | :--- | :--- | :--- |
   | [MediaMTX](https://github.com/bluenviron/mediamtx/releases) | `mediamtx.exe` from the `windows_amd64` archive | everything |
   | [ffmpeg](https://www.gyan.dev/ffmpeg/builds/) | `ffmpeg.exe` from the `bin` folder of the archive | player, restreaming |
   | [mpv](https://mpv.io/installation/) | `mpv.exe` | player |

3. Start CastBuddy with a double click and open <http://127.0.0.1:8080>. Windows may warn about an unknown program, because it is not signed: *More info* → *Run anyway*.

</details>

<details>
<summary><b>Linux</b></summary>

The ready-made program needs a 64-bit PC and Debian 12, Ubuntu 22.04 or anything newer.

1. Install ffmpeg and mpv:

   ```bash
   sudo apt install ffmpeg mpv
   ```

2. Put `castbuddy-…-linux-x86_64` from the [latest release](https://github.com/mikakod/CastBuddy/releases/latest) and `mediamtx` from the `linux_amd64` archive of [MediaMTX](https://github.com/bluenviron/mediamtx/releases) into one folder.
3. Start CastBuddy there and open <http://127.0.0.1:8080>:

   ```bash
   chmod +x castbuddy-*-linux-x86_64 && ./castbuddy-*-linux-x86_64
   ```

</details>

<details>
<summary><b>macOS</b></summary>

There is no ready-made program for macOS. Use [Docker](#docker), or install the helpers and [build it yourself](#build-it-yourself):

```bash
brew install mediamtx ffmpeg mpv
```

</details>

<details>
<summary><b>Docker</b></summary>

One command, nothing else to install: see [Docker](#docker).

</details>

### 2. Go live

**With OBS:** Settings → Stream → Service *Custom…*, then

| Server | Stream Key |
| :--- | :--- |
| `rtmp://127.0.0.1:1935` | `ingest` |

> [!TIP]
> Set the keyframe interval to **2 s** (Settings → Output → Output Mode *Advanced*). Viewers are then about 4 seconds behind you instead of 9, and links open much faster. H.264 video plays in every browser; HEVC and AV1 do not.

**With a video file:** put it into the media folder (`media_dir` in the [settings](#settings), at first the folder you start CastBuddy from) and pick it in the **Player** card.

**With VLC:** the dashboard has a ready-made command. It streams a file with full sound while your own speakers stay silent.

### 3. Share it

Create a link under **Share links** and open it. This is what your friends will see:

<img src="docs/watch.webp" alt="The watch page in a browser: only the running video, its title and a button for the sound" width="560">

So far the link works on this computer only. Now decide who else should be able to use it.

---

## Sharing beyond your computer

| Who should be able to watch? | How | Encrypted | You need |
| :--- | :--- | :---: | :--- |
| Devices in your home network | [Open the share port](#devices-in-your-home-network) | no | nothing |
| Friends who use Tailscale too | [Tailscale Serve](#tailscale) | yes | [Tailscale](https://tailscale.com) on both sides |
| Anyone with the link, without touching your router | [Tailscale Funnel](#tailscale) | yes | Tailscale on your side; its bandwidth is limited |
| Anyone with the link, at your own address | [Caddy](#your-own-domain-with-caddy) | yes | a domain, ports 80 and 443 forwarded to you |

Only the share server is ever opened. The dashboard stays on your computer in all four cases. Every viewer uses your upload: five friends watching a 4 Mbit/s stream need 20 Mbit/s.

### Devices in your home network

In `castbuddy.toml`, then restart CastBuddy:

```toml
[server]
public_bind = "0.0.0.0"
```

Copied links now contain your computer's address in the network. Your firewall may ask whether to allow it. Do not forward this port in your router as it is, because the connection is not encrypted. Use one of the ways below for that.

### Tailscale

For friends in your Tailscale network:

```bash
tailscale serve --bg 49989
```

Or for everyone who has the link, over the internet:

```bash
tailscale funnel --bg 49989
```

Either command prints your address. Tell CastBuddy, so that copied links are right, and restart it:

```toml
[server]
public-url-enabled = true
public-url = "https://your-computer.your-network.ts.net"
```

### Your own domain with Caddy

Point the domain at your home, forward ports 80 and 443 to the computer with [Caddy](https://caddyserver.com) and put this into its `Caddyfile`. Caddy takes care of the certificate.

```
stream.example.com {
    reverse_proxy 127.0.0.1:49989
}
```

Then set `public-url = "https://stream.example.com"` as above.

Other reverse proxies work too, as long as they pass on the visitor's address as `X-Forwarded-For`. If yours runs on another machine or in a container, list it under `trusted-proxies`; otherwise all visitors look like one. An address such as `https://example.com/cast` is fine as well if the proxy removes `/cast` before it passes a request on.

### What the links look like

| Link | For |
| :--- | :--- |
| `/watch/<secret>` | the watch page for browsers |
| `/watch/<secret>/index.m3u8` | VLC, mpv, TVs and other players (in the dashboard under *For VLC and other players*) |
| `/d/<secret>` | a shared file or folder |

Whoever has a link can use it, so treat it like a password. It cannot be guessed, it can expire, and it stops working the moment you delete it.

---

## Guests streaming in

Let somebody else go live on your server from anywhere, for example a friend with OBS.

1. **Get a certificate** for your domain, for example a free one from Let's Encrypt, as two files (PEM). If Caddy already serves the domain, use the `.crt` and `.key` file from [its storage folder](https://caddyserver.com/docs/conventions#data-directory). Renewed files are picked up without a restart.
2. **Open the encrypted port** in `castbuddy.toml`:

   ```toml
   [mediamtx]
   tls_cert = "/path/to/stream.example.com.crt"
   tls_key = "/path/to/stream.example.com.key"
   rtmps_bind = "0.0.0.0"
   ```

3. Click **Restart MediaMTX** in the dashboard and forward TCP port **1936** in your router to this computer.
4. **Create a key** under *Stream keys* and send your guest the two fields *Server* and *Stream key*. In OBS they go into the fields of the same name. "Use authentication" stays unchecked.

Their stream gets its own name, for example `anna`. Create a live link for that name to share it.

While port 1936 is open, unencrypted streams are only accepted from the computer itself, and every other device needs a key, those in your home network included. `trusted_networks` makes exceptions.

> [!NOTE]
> **Only a second PC at home?** Then you need neither certificate nor key: set `rtmp_bind = "0.0.0.0"` and use `rtmp://<address of the CastBuddy computer>:1935` with the stream key `ingest`. This is not encrypted, so only do it in a network you trust.

---

## Restreaming

Add YouTube, Twitch or any other server under **Restream to**, paste the stream key you got there, and switch it on. From then on, whatever is live is sent there too. If several streams are running, yours comes before those of your guests, and a relay never jumps to another stream while its own is still on.

For encrypted destinations (`rtmps://`), CastBuddy checks that the server really is who it claims to be before it sends your key. If your **own** server has a self-signed certificate, tick *Accept any certificate* for it.

---

## The built-in player

Pick a file and it goes live as `player`. Share it with a live link for that name.

- It plays whatever mpv can play and converts it to H.264 and AAC, so it works in every browser. That needs some computing power.
- **Pause:** viewers see the last picture. After about 10 seconds the stream goes off the air. **Resume** brings it back at the same place, and open watch pages continue by themselves.
- *Also play it on this computer* opens the video on your screen, with sound. Without it, your computer stays silent.
- Only files in the media folder can be played.

---

## Docker

MediaMTX, ffmpeg and mpv are included. It runs on 64-bit PCs and on ARM (Apple Silicon, 64-bit Raspberry Pi).

**With Docker Compose**, built from the source and well locked down (no privileges, read-only system, limited memory):

```bash
git clone https://github.com/mikakod/CastBuddy.git
docker compose -f CastBuddy/deploy/docker-compose.yml up -d --build
```

Your videos go into `CastBuddy/deploy/data/media`, and the settings are in `CastBuddy/deploy/data/castbuddy.toml`. On Linux, if your user ID is not 1000, run `sudo chown -R 1000:1000 CastBuddy/deploy/data` once.

**With a single command** and your videos in the folder `media`. It uses the latest release, which has to be [0.2.0 or newer](#quick-start):

```bash
docker run -d --name castbuddy --restart unless-stopped -p 127.0.0.1:8080:8080 -p 49989:49989 -v castbuddy-data:/data -v "$PWD/media:/media:ro" ghcr.io/mikakod/castbuddy:latest
```

Either way, the dashboard is at <http://127.0.0.1:8080>. Good to know:

- The share port 49989 is open to your home network from the start. If a reverse proxy runs on the same machine, publish it as `127.0.0.1:49989:49989` instead and set `trusted-proxies = ["172.16.0.0/12"]`.
- The preview uses HLS in a container, because WebRTC cannot connect there.
- To use a MediaMTX that is already running somewhere else, set `mode = "external"` and see [`deploy/mediamtx.yml`](deploy/mediamtx.yml).

### OBS and the container

For safety, nothing outside the container can stream in at first. To let OBS on the same computer in:

- **Docker Compose:** set `rtmp_bind = "0.0.0.0"` in `castbuddy.toml` and remove the `# ` in front of `- "127.0.0.1:1935:1935"` in `docker-compose.yml`. Then:

  ```bash
  docker compose -f CastBuddy/deploy/docker-compose.yml up -d --force-recreate
  ```

- **Single command:** remove the container with `docker rm -f castbuddy` (your settings stay), start it again with `-p 127.0.0.1:1935:1935` added, and change the setting:

  ```bash
  docker exec castbuddy sed -i 's/^rtmp_bind = .*/rtmp_bind = "0.0.0.0"/' /data/castbuddy.toml
  docker restart castbuddy
  ```

If you also [let guests in](#guests-streaming-in), the container only takes encrypted streams. Create a key for yourself under *Stream keys* and use its two fields in OBS.

---

## Settings

CastBuddy creates `castbuddy.toml` on its first start, in the folder you start it from, with every setting explained. Your comments stay when the dashboard saves something. Changes under `[server]` need a restart of CastBuddy, changes under `[mediamtx]` a click on **Restart MediaMTX**. The dashboard tells you about typos and about changes that are still waiting for a restart.

| `[server]` | Default | |
| :--- | :--- | :--- |
| `media_dir` | `"."` | folder with your videos, for the player and for sharing |
| `public_bind`, `public_port` | `"127.0.0.1"`, `49989` | where the share server listens |
| `public-url-enabled`, `public-url` | `false`, – | the address your friends use, for the links you copy |
| `trusted-proxies` | – | reverse proxies on other machines or in containers |
| `enable-logging` | `true` | `false` = write down nothing about visitors |
| `log-retention-days` | `30` | delete older log files, `0` = never |
| `ffmpeg`, `mpv` | `"ffmpeg"`, `"mpv"` | looked for next to CastBuddy, then on the `PATH` |

| `[mediamtx]` | Default | |
| :--- | :--- | :--- |
| `tls_cert`, `tls_key`, `rtmps_bind` | – | [guests over the internet](#guests-streaming-in) |
| `rtmp_bind` | `"127.0.0.1"` | `"0.0.0.0"` = OBS on a second PC in your network |
| `trusted_networks` | – | who may stream and watch without a key, e.g. `["192.168.1.0/24"]` |
| `public_host` | from `public-url` | host name in the address for guests |
| `strict` | `false` | `true` = MediaMTX does not even know names other than `ingest`, `player` and those of your keys |
| `binary` | `"mediamtx"` | looked for next to CastBuddy, then on the `PATH` |

The complete list with explanations is in [`castbuddy.example.toml`](castbuddy.example.toml). To use another file, give it as an argument: `castbuddy my-settings.toml`.

---

## Security and privacy

| Port | What | Who can reach it |
| :--- | :--- | :--- |
| `8080` | dashboard and API | **only your computer.** There is no login, so never open it |
| `49989` | share links | your computer until you [open it](#sharing-beyond-your-computer). Made for the public |
| `1936` | guests (RTMPS) | closed until you [set a certificate](#guests-streaming-in) |
| `1935` | your own stream (RTMP) | only your computer until you change `rtmp_bind` |
| `8888`, `8889`, `9997`, UDP `8189` | inside MediaMTX | only CastBuddy itself |

**What protects you**

- The share server is separate from the dashboard. It knows watch pages and downloads and nothing else, stays inside the media folder, and never hands out hidden files or CastBuddy's own.
- Links contain 128 bits of randomness and stream keys 256. MediaMTX only gets a fingerprint of the keys.
- Websites you visit can neither control CastBuddy nor watch your stream or go live, whatever tricks they use to reach your own computer.
- Every visitor has limits, so that one of them cannot slow down everybody else.
- `castbuddy.toml` contains your keys and links. On Linux and macOS, only your user can read it. Never post it anywhere.

**What to keep in mind**

- Everyone who uses your computer can use the dashboard as well.
- Plain `rtmp://` and `http://` are not encrypted. Over the internet, use the ways described above.
- Some builds of ffmpeg 7 and older (those with OpenSSL) check the certificate of a server you restream to, but not whether it belongs to that address. The Docker image, the packages of Ubuntu and the Windows builds linked above do.

**The dashboard from another computer:** use an SSH tunnel, then open <http://127.0.0.1:8080> as usual.

```bash
ssh -L 8080:127.0.0.1:8080 you@your-server
```

**Found a security problem?** Please [report it privately](https://github.com/mikakod/CastBuddy/security/advisories/new) instead of opening an issue.

### Logs

CastBuddy writes to the console and to `logs/castbuddy.log.<date>`: who opened or downloaded which link, who went live, what was refused, and errors. To see who watched:

```bash
grep " access: share:" logs/castbuddy.log.*
```

```powershell
Select-String -Path logs\castbuddy.log.* -Pattern " access: share:"
```

With `enable-logging = false`, no visitor's address is written down anywhere. All limits and checks keep working.

> [!WARNING]
> If you offer this to the public, especially in the EU/EEA, complying with the GDPR is your job. The log contains IP addresses, which are personal data: you need a legal basis, a limit on how long you keep them (`log-retention-days`) and a notice that your visitors can see. If you switch logging off, CastBuddy records no visitor addresses at all.

---

## When something does not work

| What you see | What to do |
| :--- | :--- |
| *MediaMTX is down* | Put `mediamtx` next to CastBuddy or set `binary` under `[mediamtx]`. The message says what is wrong. |
| *cannot listen on 127.0.0.1:8080* | CastBuddy is already running, or another program uses the port. Change `port` under `[server]`. |
| The dashboard answers *open the dashboard as http://127.0.0.1…* | It only answers to that name. From another computer, use an [SSH tunnel](#security-and-privacy). |
| A link works for you but not for friends | See [Sharing beyond your computer](#sharing-beyond-your-computer). |
| The picture takes long to appear, or viewers are far behind | Set the keyframe interval in OBS to 2 s. |
| Friends hear sound but see no picture | Switch OBS from HEVC or AV1 to H.264. |
| VLC cannot open a link | VLC needs the address that ends in `/index.m3u8`. |
| The WebRTC preview is silent or changes to HLS | WebRTC cannot carry the sound of OBS, nor video with B-frames. Use HLS, or set B-frames to 0 in OBS. |
| A destination *cannot prove who it is* | If it is your own server: *Edit* → *Accept any certificate*. If it is YouTube, somebody may be intercepting your connection. |

Still stuck? [Open an issue](https://github.com/mikakod/CastBuddy/issues) with your version (at the bottom of the dashboard) and what the log says. Leave out stream keys, links and your `castbuddy.toml`. An automatic check hides comments that try to spread malware; if yours was hidden by mistake, just say so.

### Updating from 0.1.1 or older

Replace the program, or get the new image. Your settings, keys and links stay. The dashboard is inside the program now, so you can delete an old `web` folder next to it. What is different:

- **Watching without a link** is no longer possible from outside your home network.
- **Port 1936 open?** Then devices in your home network need a stream key too, unless you list them under `trusted_networks`.
- **Restreaming** checks certificates. Your own server with a self-signed one needs *Accept any certificate*.
- **MediaMTX's own ports** (`8888`, `8889`, `9997`) only talk to CastBuddy now. Watch through a share link and let scripts use the [CastBuddy API](#api). If you open `hls_bind` to your network, port 8888 works as before.
- **Logs** are deleted after 30 days unless you change `log-retention-days`.
- **Hidden files** are neither listed nor shared.
- **The stream key “My scene”** from the old example file no longer works, because everybody could read it on GitHub. If you used it, delete it and create a new one.
- **`mode = "external"`** needs a new `mediamtx.yml`: see [`deploy/mediamtx.yml`](deploy/mediamtx.yml).

---

## API

Everything the dashboard does is also available to your scripts, on the same computer and without a login.

```bash
API=http://127.0.0.1:8080/api/v1
JSON="content-type: application/json"

curl "$API/status"
curl -X POST "$API/player/play" -H "$JSON" -d '{"file": "films/night.mp4"}'
curl -X POST "$API/player/seek" -H "$JSON" -d '{"position": 120}'
curl -X POST "$API/player/pause"
curl -X POST "$API/shares" -H "$JSON" -d '{"name": "Movie night", "kind": "live", "target": "player"}'
```

<details>
<summary><b>All addresses</b></summary>

| Method and path below `/api/v1` | Body | |
| :--- | :--- | :--- |
| `GET /status` | | what is live, viewers, destinations, problems |
| `GET /config` | | the settings in use, **with all keys** |
| `GET /sources`, `GET /sources/vlc?file=…` | | settings for OBS, the command for VLC |
| `GET /shares` | | all links |
| `POST /shares` | `name`, `kind` (`live`, `file`, `folder`), `target`, `expires` | `target` is a stream or a path in the media folder, `expires` a Unix time (`0` = never). The answer contains the `path` of the link |
| `DELETE /shares/{id}` | | |
| `GET /publish-keys` | | all stream keys |
| `POST /publish-keys` | `name` | |
| `POST /publish-keys/{id}/enable`, `…/disable` | | |
| `DELETE /publish-keys/{id}` | | |
| `GET /destinations` | | all destinations |
| `POST /destinations`, `PUT /destinations/{id}` | `name`, `url`, `key`, `accept_any_certificate` | |
| `POST /destinations/{id}/enable`, `…/disable` | | |
| `DELETE /destinations/{id}` | | |
| `GET /player/status` | | file, position, length, paused, error |
| `GET /player/browse?dir=…` | | files in the media folder |
| `POST /player/play` | `file`, `monitor` | `monitor`: also play it on this computer |
| `POST /player/pause`, `/resume`, `/stop` | | |
| `POST /player/seek` | `position` | in seconds |
| `POST /player/monitor` | `monitor` | `true` or `false` |
| `POST /mediamtx/restart` | | |

Errors come as plain text with a matching status code.

</details>

---

## Build it yourself

You need current stable [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 22 or newer, and MediaMTX, ffmpeg and mpv next to the program or on the `PATH`. Build the dashboard first, because it becomes part of the program:

```bash
git clone https://github.com/mikakod/CastBuddy.git
cd CastBuddy
npm --prefix web ci
npm --prefix web run build
cargo run --release
```

The finished program is `target/release/castbuddy`. It works on its own, so you can copy it anywhere.

<details>
<summary><b>For developers</b></summary>

| Folder | |
| :--- | :--- |
| `crates/castbuddy/` | the program (Rust, axum) and the watch page |
| `web/` | the dashboard (React, Vite) |
| `deploy/` | Docker Compose, settings for the container, example for an external MediaMTX |
| `.github/` | tests, releases, weekly check for known vulnerabilities, comment guard for issues |

`npm --prefix web run dev` serves the dashboard on <http://localhost:5173> with live reload while CastBuddy is running. The checks that also run on GitHub:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`.github/smoke-test.sh` builds on the container: it goes live, watches, downloads and checks which ports are open. Run it on a fresh checkout after `docker compose -f deploy/docker-compose.yml build`.

**A new release:** raise the version in `crates/castbuddy/Cargo.toml`, then open the *Actions* tab → *Release* → *Run workflow*. As it is, that is a rehearsal that publishes nothing. With *Publish this version* ticked, it creates the tag and the Docker image, and a draft with the programs for Windows and Linux. Click *Publish* on the draft, and the release is out.

</details>

---

## Support

CastBuddy is free and open source. If you enjoy it, you can support me on Ko-fi. Thank you!

<a href="https://ko-fi.com/mikakod"><img src="https://ko-fi.com/img/githubbutton_sm.svg" alt="Support me on Ko-fi" height="36"></a>

## Credits

CastBuddy would not exist without these projects. Thank you!

[MediaMTX](https://github.com/bluenviron/mediamtx) receives and serves every stream · [FFmpeg](https://ffmpeg.org) sends them on · [mpv](https://mpv.io) plays the files · [hls.js](https://github.com/video-dev/hls.js) shows them in the browser · [Axum](https://github.com/tokio-rs/axum) and [Tokio](https://github.com/tokio-rs/tokio) run the server · [React](https://github.com/facebook/react) and [Vite](https://github.com/vitejs/vite) the dashboard

Released under the [MIT license](LICENSE).
