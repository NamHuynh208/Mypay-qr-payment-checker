//! `mypay install`: starts Mypay with the computer and again if it stops, through
//! systemd, launchd or the Task Scheduler. No administrator rights needed.
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const PROGRAM: &str = if cfg!(windows) { "mypay.exe" } else { "mypay" };
const LOG: &str = "mypay.log";
/// A log larger than this is set aside at the next start.
const LOG_LIMIT: u64 = 10 * 1024 * 1024;

/// `prepare` creates the settings in the current folder and returns the address of the server.
pub fn install(prepare: impl FnOnce() -> Result<SocketAddrV4>) -> Result<()> {
    os::check()?;
    let folder = folder()?;
    #[cfg(target_os = "linux")]
    os::check_owner(&folder)?;
    fs::create_dir_all(&folder)?;
    std::env::set_current_dir(&folder)?;
    let address = prepare()?;

    let program = folder.join(PROGRAM);
    os::stop(&folder)?;
    let port = address.port();
    if let Err(error) = retry(10, || Ok(TcpListener::bind(address).map(drop)?)) {
        if program.exists() {
            // The installed version comes back by itself once the port is free.
            let _ = os::start(&program);
        }
        return Err(error.context(format!(
            "Port {port} is used by another program. Close it, or add the line PORT={} to {}, then try again",
            port.wrapping_add(1),
            folder.join(".env").display()
        )));
    }

    let start = || {
        os::start(&program)?;
        if retry(30, || answers(address)).is_err() {
            let log = fs::read_to_string(LOG).unwrap_or_default();
            let lines: Vec<_> = log.lines().collect();
            let end = lines[lines.len().saturating_sub(10)..].join("\n");
            bail!(
                "The server does not answer. End of {}:\n{end}",
                folder.join(LOG).display()
            );
        }
        Ok(())
    };
    replace(&std::env::current_exe()?, &program, start, || os::stop(&folder))?;
    let awake = if cfg!(any(windows, target_os = "macos")) {
        ". It will not go to sleep by itself, but closing a laptop still does it"
    } else {
        " and not asleep"
    };
    println!(
        "Mypay is running: http://localhost:{port}
It starts with this computer and again if it stops.
Transfers are only seen while this computer is on{awake}.

  Data and password  {}
  Log                {}
  Turn it off        \"{}\" uninstall",
        folder.join("config").display(),
        folder.join(LOG).display(),
        program.display()
    );
    Ok(())
}

/// Stops Mypay and no longer starts it with the computer. The data stays.
pub fn uninstall() -> Result<()> {
    os::check()?;
    let folder = folder()?;
    os::stop(&folder)?;
    println!(
        "Mypay is off and no longer starts with this computer. Your data is still in {}",
        folder.display()
    );
    Ok(())
}

/// What the system starts: works in the folder of the program and returns the log file.
pub fn enter() -> Result<File> {
    let program = std::env::current_exe()?;
    std::env::set_current_dir(program.parent().context("no folder")?)?;
    if fs::metadata(LOG).is_ok_and(|log| log.len() > LOG_LIMIT) {
        let _ = fs::rename(LOG, "mypay.old.log");
    }
    #[cfg(windows)]
    {
        // Open until this process ends, so nobody can delete the file before.
        let mut file =
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut File::options(), FILE_SHARE_READ)
                .create(true)
                .write(true)
                .truncate(true)
                .open(PID)?;
        write!(file, "{}", std::process::id())?;
        std::mem::forget(file);
    }
    let mut options = File::options();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(LOG)?)
}
#[cfg(windows)]
const PID: &str = "mypay.pid";
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 1;

/// Keeps this computer from going to sleep by itself while Mypay runs. The screen still turns off.
pub fn keep_awake() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        const ES_SYSTEM_REQUIRED: u32 = 1;
        // Lasts as long as the calling thread, so call it from the main one.
        // SAFETY: takes a number and returns a number.
        if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) } == 0 {
            tracing::warn!("Windows may put this computer to sleep, and Mypay with it");
        }
    }
    // Ends together with this process.
    #[cfg(target_os = "macos")]
    if let Err(error) = Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &std::process::id().to_string()])
        .spawn()
    {
        tracing::warn!("This Mac may go to sleep, and Mypay with it: {error}");
    }
    // Linux servers do not sleep, and a service may not stop a desktop from doing so.
}

/// Whether Mypay answers on this address.
pub fn answers(address: SocketAddrV4) -> Result<()> {
    let ip = match *address.ip() {
        Ipv4Addr::UNSPECIFIED => Ipv4Addr::LOCALHOST,
        ip => ip,
    };
    let mut stream = TcpStream::connect((ip, address.port()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET /login HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut status = [0; 12];
    stream.read_exact(&mut status)?;
    // /login answers 200, or redirects to / when Cloudflare Access is used.
    ensure!(
        matches!(&status[9..10], b"2" | b"3"),
        "The server gave a wrong answer"
    );
    Ok(())
}

/// MYPAY_DIR, a folder that already has settings, or the one the install scripts use.
fn folder() -> Result<PathBuf> {
    if let Some(folder) = std::env::var_os("MYPAY_DIR").filter(|folder| !folder.is_empty()) {
        return Ok(std::path::absolute(folder)?);
    }
    let program = std::env::current_exe()?;
    let candidates = [
        program.parent().map(Path::to_path_buf),
        std::env::current_dir().ok(),
    ];
    if let Some(folder) = candidates
        .into_iter()
        .flatten()
        .find(|folder| folder.join("config/config.yml").exists())
    {
        return Ok(folder);
    }
    let home = std::env::home_dir().context("Could not find your home folder, set MYPAY_DIR")?;
    Ok(home.join("mypay"))
}

/// Installs the `new` program. An update that does not start gives way to the version before it.
fn replace(
    new: &Path,
    program: &Path,
    start: impl Fn() -> Result<()>,
    stop: impl Fn() -> Result<()>,
) -> Result<()> {
    let old = program.with_extension("old");
    let is_update = program.exists() && fs::canonicalize(new)? != fs::canonicalize(program)?;
    let kept = if is_update { copy_to(program, &old) } else { Ok(()) };
    let updated = kept.and_then(|()| copy_to(new, program)).and_then(|()| start());
    if is_update {
        if let Err(error) = updated {
            // Not to stderr: there PowerShell may take it for the end of the installation.
            println!("{error:#}\n\nThe update failed. Going back to the version from before...");
            stop()?;
            if old.exists() {
                copy_to(&old, program)?;
            }
            start().context("The version from before does not start either")?;
            let _ = fs::remove_file(old);
            bail!("Mypay was not updated. The version from before runs again");
        }
        let _ = fs::remove_file(old);
    }
    updated
}

/// Through a rename, so a failed copy never leaves half a program.
fn copy_to(from: &Path, to: &Path) -> Result<()> {
    if fs::canonicalize(from)? == fs::canonicalize(to).unwrap_or_default() {
        return Ok(());
    }
    let new = to.with_extension("new");
    fs::copy(from, &new)?;
    // Windows keeps the old program locked for a moment after it stops.
    retry(15, || Ok(fs::rename(&new, to)?)).with_context(|| format!("Could not replace {}", to.display()))
}

fn retry(seconds: u32, mut attempt: impl FnMut() -> Result<()>) -> Result<()> {
    for _ in 1..seconds {
        if attempt().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    attempt()
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Could not run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(any(windows, target_os = "macos", test))]
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .context("The folder name has characters that are not valid Unicode")
}

/// systemd does not expand $ in the path of the program.
#[cfg(any(target_os = "linux", test))]
fn unit(program: &str, wanted_by: &str) -> String {
    let program = program
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!(
        "[Unit]
Description=Mypay

[Service]
ExecStart=\"{program}\" background
Restart=always
RestartSec=10

[Install]
WantedBy={wanted_by}
"
    )
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;

    fn is_root() -> Result<bool> {
        Ok(run("id", &["-u"])? == "0")
    }

    fn systemctl(args: &[&str]) -> Result<String> {
        if is_root()? {
            return run("systemctl", args);
        }
        run("systemctl", &[&["--user"], args].concat())
    }

    fn unit_path() -> Result<PathBuf> {
        if is_root()? {
            return Ok("/etc/systemd/system/mypay.service".into());
        }
        let home = std::env::home_dir().context("Could not find your home folder")?;
        Ok(home.join(".config/systemd/user/mypay.service"))
    }

    pub fn check() -> Result<()> {
        ensure!(
            Path::new("/run/systemd/system").exists(),
            "This system does not use systemd. Run mypay with its own service manager, or in tmux"
        );
        // Answers only when the systemd of this account can be reached.
        systemctl(&["show-environment"]).map(drop)
    }

    /// Whether no other account can put another program in this folder.
    pub fn only_for_root(folder: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let mut parents = folder.ancestors().filter_map(|folder| folder.metadata().ok());
        parents.all(|folder| folder.uid() == 0)
    }

    pub fn check_owner(folder: &Path) -> Result<()> {
        ensure!(
            !is_root()? || only_for_root(folder),
            "{} belongs to another account, and Mypay would run with all rights there. Run this command without sudo",
            folder.display()
        );
        Ok(())
    }

    pub fn stop(_folder: &Path) -> Result<()> {
        let path = unit_path()?;
        if path.exists() {
            systemctl(&["disable", "--now", "mypay"])?;
            fs::remove_file(path)?;
            systemctl(&["daemon-reload"])?;
        }
        Ok(())
    }

    pub fn start(program: &Path) -> Result<()> {
        let (path, is_root) = (unit_path()?, is_root()?);
        fs::create_dir_all(path.parent().context("no folder")?)?;
        let wanted_by = if is_root {
            "multi-user.target"
        } else {
            "default.target"
        };
        fs::write(&path, unit(text(program)?, wanted_by))?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", "--now", "mypay"])?;
        // Without it, Mypay would only run while this account is logged in.
        if !is_root && run("loginctl", &["enable-linger"]).is_err() {
            eprintln!(
                "Mypay stops when you log out. To keep it running: sudo loginctl enable-linger \"$USER\"\n"
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    const LABEL: &str = "io.github.namhuynh208.mypay";

    fn domain() -> Result<String> {
        Ok(format!("gui/{}", run("id", &["-u"])?))
    }

    fn plist_path() -> Result<PathBuf> {
        let home = std::env::home_dir().context("Could not find your home folder")?;
        Ok(home.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    }

    pub fn check() -> Result<()> {
        ensure!(
            run("id", &["-u"])? != "0",
            "Run this command without sudo, Mypay starts when you log in"
        );
        Ok(())
    }

    pub fn stop(_folder: &Path) -> Result<()> {
        let path = plist_path()?;
        if path.exists() {
            // Fails when it is not running, which is fine.
            let _ = run("launchctl", &["bootout", &format!("{}/{LABEL}", domain()?)]);
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn start(program: &Path) -> Result<()> {
        let path = plist_path()?;
        fs::create_dir_all(path.parent().context("no folder")?)?;
        let program = xml(text(program)?);
        fs::write(
            &path,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{program}</string><string>background</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
"#
            ),
        )?;
        let domain = domain()?;
        // launchd needs a moment to forget the version that was just stopped.
        retry(10, || {
            run("launchctl", &["bootstrap", &domain, text(&path)?]).map(drop)
        })
    }
}

/// conhost --headless keeps the console window of the program hidden. The second trigger
/// starts Mypay again after a crash; it does nothing while Mypay runs.
#[cfg(any(windows, test))]
fn task(program: &str, user: &str) -> String {
    let (program, user) = (xml(program), xml(user));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger><UserId>{user}</UserId></LogonTrigger>
    <TimeTrigger>
      <Repetition><Interval>PT1M</Interval></Repetition>
      <StartBoundary>2025-01-01T00:00:00</StartBoundary>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>conhost.exe</Command>
      <Arguments>--headless "{program}" background</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

#[cfg(windows)]
mod os {
    use super::*;

    const TASK: &str = "Mypay";

    pub fn check() -> Result<()> {
        Ok(())
    }

    pub fn stop(folder: &Path) -> Result<()> {
        if run("schtasks", &["/Query", "/TN", TASK]).is_ok() {
            // First, or the task would start Mypay again.
            run("schtasks", &["/Delete", "/TN", TASK, "/F"])?;
        }
        // Ending a task leaves the program and its browser running. When the file can be
        // deleted, Mypay has already ended and another program may have its number.
        let pid = folder.join(PID);
        if let Ok(id) = fs::read_to_string(&pid) {
            if fs::remove_file(&pid).is_err() {
                run("taskkill", &["/F", "/T", "/PID", &id])?;
                retry(10, || Ok(fs::remove_file(&pid)?))?;
            }
        }
        Ok(())
    }

    pub fn start(program: &Path) -> Result<()> {
        // Not from the output of whoami, whose encoding cannot be trusted with accents.
        let name = |key| std::env::var(key).with_context(|| format!("{key} is not set"));
        let user = format!("{}\\{}", name("USERDOMAIN")?, name("USERNAME")?);
        let path = program.with_file_name("mypay-task.xml");
        let utf16: Vec<u8> = "\u{feff}"
            .encode_utf16()
            .chain(task(text(program)?, &user).encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(&path, utf16)?;
        let created = run("schtasks", &["/Create", "/TN", TASK, "/XML", text(&path)?, "/F"]);
        fs::remove_file(path)?;
        created?;
        run("schtasks", &["/Run", "/TN", TASK]).map(drop)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod os {
    use super::*;

    pub fn check() -> Result<()> {
        bail!("Only for Windows, macOS and Linux")
    }
    pub fn stop(_: &Path) -> Result<()> {
        check()
    }
    pub fn start(_: &Path) -> Result<()> {
        check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_characters_in_the_folder_name() {
        let unit = unit(r#"/home/a b/50% "x" $HOME/mypay"#, "default.target");
        assert!(
            unit.contains(r#"ExecStart="/home/a b/50%% \"x\" $HOME/mypay" background"#),
            "{unit}"
        );
        let task = task(r"C:\R&D <1>\mypay.exe", r"PC\Đỗ & An");
        assert!(task.contains(r#"--headless "C:\R&amp;D &lt;1&gt;\mypay.exe" background"#));
        assert_eq!(task.matches(r"<UserId>PC\Đỗ &amp; An</UserId>").count(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_does_not_run_programs_of_others() {
        assert!(os::only_for_root(Path::new("/usr/bin")));
        let folder = tempfile::tempdir().unwrap();
        // Only root can do this. For anyone else the folder is not root's already.
        let _ = std::os::unix::fs::chown(folder.path(), Some(1000), None);
        assert!(!os::only_for_root(&folder.path().join("mypay")));
    }

    #[test]
    fn replaces_the_program() {
        let folder = tempfile::tempdir().unwrap();
        let (new, old) = (folder.path().join("download"), folder.path().join(PROGRAM));
        fs::write(&new, "2").unwrap();
        fs::write(&old, "1").unwrap();
        copy_to(&new, &old).unwrap();
        copy_to(&old, &old).unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "2");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_version_that_does_not_start_gives_way_to_the_one_before() {
        let folder = tempfile::tempdir().unwrap();
        let (new, program) = (folder.path().join("download"), folder.path().join(PROGRAM));
        let log = std::cell::RefCell::new(String::new());
        let install = |version: &str| {
            fs::write(&new, version).unwrap();
            log.borrow_mut().clear();
            let start = || {
                let version = fs::read_to_string(&program)?;
                log.borrow_mut().push_str(&version);
                ensure!(!version.contains("broken"), "no answer");
                Ok(())
            };
            let stop = || {
                log.borrow_mut().push_str(" stop ");
                Ok(())
            };
            let result = replace(&new, &program, start, stop).map_err(|error| error.to_string());
            // Only the download and the program stay.
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
            (result, log.borrow().clone())
        };
        assert_eq!(install("broken 1"), (Err("no answer".into()), "broken 1".into()));
        // The first installation has nothing to go back to, and the next try replaces it.
        assert_eq!(install("2"), (Ok(()), "2".into()));
        let (result, steps) = install("broken 3");
        assert_eq!(
            result.unwrap_err(),
            "Mypay was not updated. The version from before runs again"
        );
        assert_eq!(steps, "broken 3 stop 2");
        assert_eq!(fs::read_to_string(&program).unwrap(), "2");
        assert_eq!(install("4"), (Ok(()), "4".into()));
    }
}
