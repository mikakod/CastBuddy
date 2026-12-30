//! The few things that need the operating system directly.
#![allow(unsafe_code)]

/// Prepare a helper process (MediaMTX, ffmpeg, mpv): no console window
/// flashing up on Windows, and no orphan left behind on Linux when the daemon
/// is killed the hard way.
pub fn prepare_child(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // Linux sends the signal when the *thread* that started the child ends.
    // Tokio's worker threads live as long as the daemon, so that is fine; just
    // never start a helper from `spawn_blocking`.
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches nothing but the freshly
    // forked child.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = cmd;
}

/// What to run for a program named in the config. A bare name is looked for
/// next to this executable first and then on PATH, so unpacking everything
/// into one folder works everywhere (on Windows it always did).
pub fn program(name: &str) -> std::path::PathBuf {
    let bare = std::path::Path::new(name);
    let neighbour = || {
        let path = std::env::current_exe()
            .ok()?
            .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        path.is_file().then_some(path)
    };
    (bare.components().count() == 1)
        .then(neighbour)
        .flatten()
        .unwrap_or_else(|| bare.to_path_buf())
}

/// The file with the certificate authorities this system trusts. Windows has no
/// such file, and programs there ask the system instead.
pub fn trusted_authorities() -> Option<&'static str> {
    [
        "/etc/ssl/certs/ca-certificates.crt", // Debian, Ubuntu, Arch, Alpine
        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem", // Fedora, RHEL
        "/etc/ssl/ca-bundle.pem",             // openSUSE
        "/etc/ssl/cert.pem",                  // macOS, BSD
    ]
    .into_iter()
    .find(|p| cfg!(unix) && std::path::Path::new(p).is_file())
}

/// True inside Docker or Podman, where "this computer" is not the one the
/// operator sits at.
pub fn in_container() -> bool {
    ["/.dockerenv", "/run/.containerenv"]
        .iter()
        .any(|p| std::path::Path::new(p).exists())
}

/// The address other devices in the local network reach this machine at, for
/// links to hand out. None in a container, whose address is of no use outside.
pub fn lan_ip() -> Option<std::net::IpAddr> {
    if in_container() {
        return None;
    }
    // Connecting a UDP socket sends nothing; it only picks the interface that
    // leads to the outside world.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Windows: end every helper process together with the daemon, no matter how
/// it ends (window closed, Task Manager, crash). A leftover MediaMTX would
/// keep the ports busy and the next start would fail.
#[cfg(windows)]
pub fn tie_children_to_this_process() {
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain Win32 calls on an initialised struct of the right size.
    // The job handle is never closed on purpose: it closes with this process,
    // and that is what ends the children.
    let ok = unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        !job.is_null()
            && SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                std::mem::size_of_val(&info) as u32,
            ) != 0
            && AssignProcessToJobObject(job, GetCurrentProcess()) != 0
    };
    if !ok {
        tracing::debug!(
            "job object unavailable: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(not(windows))]
pub fn tie_children_to_this_process() {}

/// Windows: true if the window with our output was opened for this program (a
/// double click). It closes together with it, and nobody could read the error.
#[cfg(windows)]
pub fn owns_console_window() -> bool {
    let mut processes = [0; 2];
    // SAFETY: a plain Win32 call with a buffer of the stated length.
    let count = unsafe {
        windows_sys::Win32::System::Console::GetConsoleProcessList(processes.as_mut_ptr(), 2)
    };
    count == 1
}

#[cfg(not(windows))]
pub fn owns_console_window() -> bool {
    false
}

/// Raise the number of files and sockets this process may have open to what
/// the system allows (the default is 1024 on Linux and 256 on macOS, which a
/// few dozen viewers use up). Returns the limit now in force.
#[cfg(unix)]
pub fn raise_open_file_limit() -> usize {
    const ENOUGH: libc::rlim_t = 10_240; // also the most macOS accepts
                                         // SAFETY: plain FFI calls on a valid, initialised struct.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return 256;
        }
        let want = limit.rlim_max.min(ENOUGH);
        if limit.rlim_cur < want {
            let raised = libc::rlimit {
                rlim_cur: want,
                rlim_max: limit.rlim_max,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                limit = raised;
            }
        }
        limit.rlim_cur.min(ENOUGH) as usize
    }
}

#[cfg(not(unix))]
pub fn raise_open_file_limit() -> usize {
    10_240 // sockets are plain handles on Windows; no such limit applies
}
