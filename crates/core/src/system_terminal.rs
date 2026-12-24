//! Opens the operating system's terminal running the system `ssh` client on a host.
//!
//! Carapace hands over the resolved endpoint only: user, hostname, port and the identity file
//! path. No password, passphrase or token is ever passed, on the command line or in the
//! environment; the external `ssh` authenticates and checks host keys against the user's own
//! `known_hosts` by itself, and no option that weakens that check is added.
//!
//! Processes are started from an argument vector. Where a terminal only takes a command
//! string (PowerShell, Terminal.app), the host fields never become code: on Windows the argument
//! vector travels base64-encoded inside a fixed script, on macOS it is passed as arguments to
//! a fixed AppleScript that quotes each one with `quoted form of`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use data_encoding::BASE64;

use crate::error::CommandError;
use crate::ssh::{Target, TargetAuth};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    MacOs,
    /// Linux and the other Unix desktops.
    Linux,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// What the external `ssh` is given. Built from a resolved [`Target`], so variables are
/// already substituted; validated again by [`ssh_args`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub username: String,
    pub hostname: String,
    pub port: u16,
    pub identity: Option<PathBuf>,
}

impl SshTarget {
    /// Refused for a host with jump hosts: the system `ssh` is given one host and one key, so it
    /// would connect directly.
    pub fn of(target: &Target) -> Result<Self, CommandError> {
        if !target.route.is_empty() {
            return Err(invalid(crate::text!(
                "errors.systemTerminal.jumpHost",
                "Not available for hosts with a jump host. Use New terminal."
            )));
        }
        let identity = match &target.auth {
            TargetAuth::Key { key_path, .. } => {
                Some(crate::fsutil::expand_local(key_path).ok_or_else(|| {
                    invalid(crate::text!(
                        "errors.systemTerminal.keyPath",
                        "the private key path must be absolute or start with ~/"
                    ))
                })?)
            }
            TargetAuth::Password { .. } | TargetAuth::Agent => None,
        };
        Ok(Self {
            username: target.username.clone(),
            hostname: target.hostname.clone(),
            port: target.port,
            identity,
        })
    }
}

fn invalid(text: crate::text::Text) -> CommandError {
    CommandError::new("invalid_input", text)
}

const MAX_HOSTNAME: usize = 253;
const MAX_USERNAME: usize = 64;
const MAX_PATH: usize = 4096;

fn valid_hostname(value: &str) -> bool {
    (1..=MAX_HOSTNAME).contains(&value.len())
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// Letters and digits in any script, plus `. _ - @ \` (`user@domain`, `DOMAIN\user`).
fn valid_username(value: &str) -> bool {
    let len = value.chars().count();
    (1..=MAX_USERNAME).contains(&len)
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '\\'))
}

fn valid_identity(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    text.chars().count() <= MAX_PATH
        && !text.chars().any(char::is_control)
        && crate::config::validate::is_local_absolute(text)
}

/// The `ssh` arguments: `-l user -p port [-i key] -- host`. `-l` keeps an `@` in the user
/// name from being read as the host separator, and `--` ends option parsing before the host.
pub fn ssh_args(target: &SshTarget) -> Result<Vec<OsString>, CommandError> {
    if !valid_hostname(&target.hostname) {
        return Err(invalid(crate::text!(
            "errors.systemTerminal.hostname",
            "the hostname cannot be passed to ssh"
        )));
    }
    if !valid_username(&target.username) {
        return Err(invalid(crate::text!(
            "errors.systemTerminal.username",
            "the username cannot be passed to ssh"
        )));
    }
    if target.port == 0 {
        return Err(invalid(crate::text!(
            "errors.systemTerminal.port",
            "the port must be between 1 and 65535"
        )));
    }
    let mut args: Vec<OsString> = vec![
        "-l".into(),
        target.username.clone().into(),
        "-p".into(),
        target.port.to_string().into(),
    ];
    if let Some(identity) = &target.identity {
        if !valid_identity(identity) {
            return Err(invalid(crate::text!(
                "errors.systemTerminal.keyPath",
                "the private key path must be absolute or start with ~/"
            )));
        }
        args.push("-i".into());
        args.push(identity.clone().into_os_string());
    }
    args.push("--".into());
    args.push(target.hostname.clone().into());
    Ok(args)
}

/// What the finder needs from the system, so tests can describe any machine.
pub trait Probe {
    fn var(&self, name: &str) -> Option<OsString>;
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    /// `path` with its links resolved, or `path` itself.
    fn resolve(&self, path: &Path) -> PathBuf;
}

pub struct SystemProbe;

impl Probe for SystemProbe {
    fn var(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name)
    }
    fn is_file(&self, path: &Path) -> bool {
        // `wt.exe` in WindowsApps is an app execution alias, a reparse point that may not
        // open as a file.
        path.is_file()
            || (cfg!(windows) && std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()))
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn resolve(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
    }
}

/// How a Linux terminal takes the program to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecStyle {
    /// `term -e program args...` (xterm, konsole, alacritty, urxvt, st).
    DashE,
    /// `term -x program args...` (xfce4-terminal, mate-terminal, terminator: their `-e`
    /// takes one command string).
    DashX,
    /// `term -- program args...` (gnome-terminal, kgx, ptyxis).
    DoubleDash,
    /// `term program args...` (kitty, foot).
    Direct,
    /// `wezterm start -- program args...`.
    WezTerm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalKind {
    /// Runs the same PowerShell as the fallback, in a new tab.
    WindowsTerminal {
        shell: PathBuf,
    },
    PowerShell,
    MacTerminal,
    Linux(ExecStyle),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub kind: TerminalKind,
    pub program: PathBuf,
}

fn exe(os: Os, name: &str) -> String {
    match os {
        Os::Windows => format!("{name}.exe"),
        _ => name.to_owned(),
    }
}

/// `name` in `PATH`. Relative entries are skipped: they would resolve against the app's
/// current directory.
fn in_path(probe: &dyn Probe, os: Os, name: &str) -> Option<PathBuf> {
    let path = probe.var("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(exe(os, name)))
        .find(|candidate| probe.is_file(candidate))
}

fn system_root(probe: &dyn Probe) -> PathBuf {
    probe
        .var("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Terminals known to run what follows their option as an argument vector. Others
/// (lxterminal, qterminal, sakura, terminology, tilix...) join and re-split it, which would let
/// a space or quote in a host field become an ssh option or shell code: they are skipped.
fn linux_style(name: &str) -> Option<ExecStyle> {
    Some(match name {
        "xterm" | "uxterm" | "konsole" | "alacritty" | "urxvt" | "urxvtc" | "rxvt-unicode"
        | "st" => ExecStyle::DashE,
        "gnome-terminal" | "kgx" | "gnome-console" | "ptyxis" => ExecStyle::DoubleDash,
        "kitty" | "foot" | "footclient" => ExecStyle::Direct,
        "wezterm" => ExecStyle::WezTerm,
        "xfce4-terminal" | "mate-terminal" | "terminator" => ExecStyle::DashX,
        _ => return None,
    })
}

/// `program` as a supported terminal, judged on its link target (`x-terminal-emulator`
/// points to the terminal actually used). A Debian `<name>.wrapper` is replaced by the
/// `<name>` next to it, called directly.
fn linux_terminal(probe: &dyn Probe, program: PathBuf) -> Option<Terminal> {
    let resolved = probe.resolve(&program);
    let name = resolved.file_name()?.to_str()?.to_owned();
    let (program, name) = match name.strip_suffix(".wrapper") {
        Some(real) => {
            let sibling = resolved.with_file_name(real);
            if !probe.is_file(&sibling) {
                return None;
            }
            (sibling, real.to_owned())
        }
        None => (program, name),
    };
    Some(Terminal {
        kind: TerminalKind::Linux(linux_style(&name)?),
        program,
    })
}

/// Tried in this order after `$TERMINAL`; only supported ones count (see [`linux_style`]).
const LINUX_TERMINALS: &[&str] = &[
    "x-terminal-emulator",
    "gnome-terminal",
    "konsole",
    "xterm",
    "kgx",
    "ptyxis",
    "xfce4-terminal",
    "mate-terminal",
    "terminator",
    "alacritty",
    "kitty",
    "foot",
    "wezterm",
];

const MAC_TERMINALS: &[&str] = &[
    "/System/Applications/Utilities/Terminal.app",
    "/Applications/Utilities/Terminal.app",
];

const OSASCRIPT: &str = "/usr/bin/osascript";

/// The terminal to open: on Windows, Windows Terminal, else Windows PowerShell; on macOS,
/// Terminal.app; elsewhere `$TERMINAL`, then the first supported one of [`LINUX_TERMINALS`]
/// in `PATH`.
pub fn find_terminal(os: Os, probe: &dyn Probe) -> Option<Terminal> {
    match os {
        Os::Windows => {
            let shell = powershell(probe);
            if !probe.is_file(&shell) {
                return None;
            }
            Some(match in_path(probe, os, "wt") {
                Some(program) => Terminal {
                    kind: TerminalKind::WindowsTerminal { shell },
                    program,
                },
                None => Terminal {
                    kind: TerminalKind::PowerShell,
                    program: shell,
                },
            })
        }
        Os::MacOs => {
            let found = MAC_TERMINALS.iter().any(|app| probe.is_dir(Path::new(app)));
            (found && probe.is_file(Path::new(OSASCRIPT))).then(|| Terminal {
                kind: TerminalKind::MacTerminal,
                program: PathBuf::from(OSASCRIPT),
            })
        }
        Os::Linux => {
            let chosen = probe
                .var("TERMINAL")
                .and_then(|v| v.into_string().ok())
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_whitespace))
                .and_then(|v| {
                    let path = PathBuf::from(&v);
                    if path.is_absolute() {
                        probe.is_file(&path).then_some(path)
                    } else if v.contains('/') {
                        None
                    } else {
                        in_path(probe, os, &v)
                    }
                });
            chosen
                .into_iter()
                .chain(LINUX_TERMINALS.iter().filter_map(|n| in_path(probe, os, n)))
                .find_map(|program| linux_terminal(probe, program))
        }
    }
}

fn powershell(probe: &dyn Probe) -> PathBuf {
    system_root(probe).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// The `ssh` client: from `PATH`, else where the OS ships it.
pub fn find_ssh(os: Os, probe: &dyn Probe) -> Option<PathBuf> {
    if let Some(found) = in_path(probe, os, "ssh") {
        return Some(found);
    }
    let shipped = match os {
        Os::Windows => system_root(probe).join(r"System32\OpenSSH\ssh.exe"),
        Os::MacOs | Os::Linux => PathBuf::from("/usr/bin/ssh"),
    };
    probe.is_file(&shipped).then_some(shipped)
}

/// A process to start: program, arguments, and on Windows whether it gets its own console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub new_console: bool,
}

/// Windows' command line limit is 32767 characters; stay clear of it.
const MAX_COMMAND_LINE: usize = 30_000;

/// The script PowerShell runs. `{ARGV}` becomes the base64 of a JSON array (`ssh` first),
/// whose alphabet cannot leave the single-quoted string. `-NoExit` keeps the window, and the
/// ssh errors in it, after ssh ends.
const POWERSHELL_SCRIPT: &str = "$a = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{ARGV}')) | ConvertFrom-Json; $r = @($a | Select-Object -Skip 1); & $a[0] @r";

/// Each argument becomes a POSIX single-quoted word through `quoted form of`; the command is
/// typed into a new Terminal window, whose shell stays open after ssh ends.
const APPLESCRIPT: &[&str] = &[
    "on run argv",
    "set cmd to \"\"",
    "repeat with a in argv",
    "set cmd to cmd & quoted form of (a as text) & \" \"",
    "end repeat",
    "tell application \"Terminal\"",
    "activate",
    "do script cmd",
    "end tell",
    "end run",
];

/// The PowerShell arguments for the argument vector `argv`.
pub fn powershell_args(argv: &[OsString]) -> Result<Vec<OsString>, CommandError> {
    let strings: Vec<&str> = argv
        .iter()
        .map(|a| a.to_str())
        .collect::<Option<_>>()
        .ok_or_else(not_unicode)?;
    let json = serde_json::to_string(&strings)
        .map_err(|_| CommandError::new("internal", "argument encoding failed"))?;
    let script = POWERSHELL_SCRIPT.replace("{ARGV}", &BASE64.encode(json.as_bytes()));
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Ok(vec![
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NoExit".into(),
        "-EncodedCommand".into(),
        BASE64.encode(&utf16).into(),
    ])
}

fn not_unicode() -> CommandError {
    invalid(crate::text!(
        "errors.systemTerminal.notUnicode",
        "a path is not valid Unicode and cannot be passed to the terminal"
    ))
}

/// What a Unix terminal may be handed. Terminal.app types the words into the user's login
/// shell, and some terminals re-parse what follows `-e`; ssh needs none of these characters
/// in a user, host, port or key path, so any of them is refused rather than escaped.
fn unix_word_safe(arg: &OsStr) -> bool {
    arg.to_str().is_some_and(|s| {
        !s.is_empty()
            && !s.chars().any(|c| {
                c.is_control() || c.is_whitespace() || "\"'`$;|&<>(){}[]*?!#~\\".contains(c)
            })
    })
}

/// The process to start for `terminal`, running `ssh` with `ssh_args`.
pub fn plan(
    terminal: &Terminal,
    ssh: &Path,
    ssh_args: &[OsString],
) -> Result<Launch, CommandError> {
    let mut argv = vec![ssh.as_os_str().to_owned()];
    argv.extend(ssh_args.iter().cloned());
    let launch = match &terminal.kind {
        TerminalKind::WindowsTerminal { shell } => {
            // `wt` splits its own command line on `;`.
            if shell.to_string_lossy().contains(';') {
                return Err(unsafe_characters());
            }
            let mut args: Vec<OsString> = vec!["new-tab".into(), "--".into(), shell.clone().into()];
            args.extend(powershell_args(&argv)?);
            Launch {
                program: terminal.program.clone(),
                args,
                new_console: false,
            }
        }
        TerminalKind::PowerShell => Launch {
            program: terminal.program.clone(),
            args: powershell_args(&argv)?,
            new_console: true,
        },
        TerminalKind::MacTerminal => {
            if !argv.iter().all(|a| unix_word_safe(a)) {
                return Err(unsafe_characters());
            }
            let mut args = Vec::new();
            for line in APPLESCRIPT {
                args.push(OsString::from("-e"));
                args.push(OsString::from(*line));
            }
            args.extend(argv);
            Launch {
                program: terminal.program.clone(),
                args,
                new_console: false,
            }
        }
        TerminalKind::Linux(style) => {
            if !argv.iter().all(|a| unix_word_safe(a)) {
                return Err(unsafe_characters());
            }
            let mut args: Vec<OsString> = match style {
                ExecStyle::DashE => vec!["-e".into()],
                ExecStyle::DashX => vec!["-x".into()],
                ExecStyle::DoubleDash => vec!["--".into()],
                ExecStyle::Direct => Vec::new(),
                ExecStyle::WezTerm => vec!["start".into(), "--".into()],
            };
            args.extend(argv);
            Launch {
                program: terminal.program.clone(),
                args,
                new_console: false,
            }
        }
    };
    let length: usize = launch.args.iter().map(|a| a.len() + 3).sum();
    if length > MAX_COMMAND_LINE {
        return Err(invalid(crate::text!(
            "errors.systemTerminal.tooLong",
            "the command line for the terminal is too long"
        )));
    }
    Ok(launch)
}

fn unsafe_characters() -> CommandError {
    invalid(crate::text!(
        "errors.systemTerminal.unsafeCharacters",
        "the key path or username holds characters the terminal cannot be given safely"
    ))
}

fn no_terminal(os: Os) -> CommandError {
    let text = match os {
        Os::Windows => crate::text!(
            "errors.systemTerminal.noTerminalWindows",
            "neither Windows Terminal nor Windows PowerShell was found"
        ),
        Os::MacOs => crate::text!(
            "errors.systemTerminal.noTerminalMac",
            "Terminal was not found in /System/Applications/Utilities"
        ),
        Os::Linux => crate::text!(
            "errors.systemTerminal.noTerminalLinux",
            "no supported terminal was found: install gnome-terminal, konsole or xterm, or set $TERMINAL to one"
        ),
    };
    CommandError::new("not_found", text)
}

fn no_ssh() -> CommandError {
    CommandError::new(
        "not_found",
        crate::text!(
            "errors.systemTerminal.noSsh",
            "the ssh client was not found; install OpenSSH"
        ),
    )
}

/// Everything short of starting the process: validated arguments, terminal and `ssh` found.
pub fn prepare(target: &SshTarget, os: Os, probe: &dyn Probe) -> Result<Launch, CommandError> {
    let args = ssh_args(target)?;
    let terminal = find_terminal(os, probe).ok_or_else(|| no_terminal(os))?;
    let ssh = find_ssh(os, probe).ok_or_else(no_ssh)?;
    plan(&terminal, &ssh, &args)
}

/// Opens the system terminal on `target`. Logs the host id only, never the command line.
pub fn open(target: &Target) -> Result<(), CommandError> {
    let launch = prepare(&SshTarget::of(target)?, Os::current(), &SystemProbe)?;
    spawn(&launch).map_err(|e| {
        log::warn!(
            "system terminal for host {} failed to start: {:?}",
            target.host_id,
            e.kind()
        );
        CommandError::new(
            "io",
            crate::text!(
                "errors.systemTerminal.startFailed",
                "the terminal could not be started"
            ),
        )
    })?;
    log::info!("system terminal opened for host {}", target.host_id);
    Ok(())
}

fn spawn(launch: &Launch) -> std::io::Result<()> {
    #[cfg(windows)]
    if launch.new_console {
        return windows::spawn_in_new_console(&launch.program, &launch.args, false);
    }
    #[cfg(not(windows))]
    let _ = launch.new_console;
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    // Reaps the launcher (wt, osascript and most Linux terminals exit at once) so it does not
    // linger as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION,
        STARTF_USESHOWWINDOW, STARTUPINFOW,
    };

    /// `std::process::Command` always hands its standard handles to the child, which then
    /// reads and writes those instead of its new console. `CreateProcessW` without
    /// `STARTF_USESTDHANDLES` gives the console's own handles.
    pub(super) fn spawn_in_new_console(
        program: &Path,
        args: &[OsString],
        hidden: bool,
    ) -> std::io::Result<()> {
        let mut line = quote(program.as_os_str().encode_wide().collect())?;
        for arg in args {
            line.push(u16::from(b' '));
            line.extend(quote(arg.encode_wide().collect())?);
        }
        line.push(0);
        let mut app: Vec<u16> = program.as_os_str().encode_wide().collect();
        app.push(0);
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        if hidden {
            startup.dwFlags = STARTF_USESHOWWINDOW;
            startup.wShowWindow = 0;
        }
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: both strings are NUL-terminated and outlive the call; the command line
        // buffer is writable as CreateProcessW requires; the structs are initialised.
        let ok = unsafe {
            CreateProcessW(
                app.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: handles returned by a successful CreateProcessW, closed once.
        unsafe {
            CloseHandle(info.hProcess);
            CloseHandle(info.hThread);
        }
        Ok(())
    }

    /// Quotes for the MSVC argument rules. Arguments here are a program path and PowerShell
    /// switches or base64, none of which holds a `"`; one that does is refused.
    pub(super) fn quote(arg: Vec<u16>) -> std::io::Result<Vec<u16>> {
        let quote = u16::from(b'"');
        if arg.contains(&quote) || arg.contains(&0) {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        if !arg.is_empty()
            && !arg
                .iter()
                .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t'))
        {
            return Ok(arg);
        }
        let mut out = vec![quote];
        let trailing = arg
            .iter()
            .rev()
            .take_while(|&&c| c == u16::from(b'\\'))
            .count();
        out.extend(arg);
        // Backslashes before the closing quote are doubled so it stays a quote.
        out.extend(std::iter::repeat_n(u16::from(b'\\'), trailing));
        out.push(quote);
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
