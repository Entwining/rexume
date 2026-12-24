#![cfg_attr(
    target_os = "macos",
    expect(
        unsafe_code,
        reason = "libc::proc_pidinfo and libc::sysctl have no safe wrappers in the dependency set; AGENTS.md records this"
    )
)]

#[cfg(target_os = "macos")]
use std::ffi::CStr;
#[cfg(target_os = "macos")]
use std::mem::{MaybeUninit, size_of};

const WRAPPERS: &[&str] = &["sh", "bash", "zsh", "dash", "fish", "env", "rexume"];

pub struct Launch {
    pub argv: Vec<String>,
    pub env: Vec<String>,
}

impl Launch {
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find_map(|entry| entry.strip_prefix(name)?.strip_prefix('='))
    }
}

fn strings(bytes: &[u8]) -> Vec<String> {
    bytes
        .strip_suffix(&[0])
        .unwrap_or(bytes)
        .split(|byte| *byte == 0)
        .map(|string| String::from_utf8_lossy(string).into_owned())
        .collect()
}

#[cfg(target_os = "linux")]
pub fn launch(pid: u32) -> Option<Launch> {
    let read = |file| std::fs::read(format!("/proc/{pid}/{file}")).ok();
    Some(Launch {
        argv: strings(&read("cmdline")?),
        env: strings(&read("environ")?),
    })
}

#[cfg(target_os = "macos")]
pub fn launch(pid: u32) -> Option<Launch> {
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        i32::try_from(pid).ok()?,
    ];
    let mut size = 0;
    // SAFETY: mib names the process arguments, size is writable, and a null buffer queries its size.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let mut bytes = vec![0; size];
    // SAFETY: bytes holds size writable bytes, and mib and size remain valid for this call.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    parse(bytes.get(..size)?)
}

/// `KERN_PROCARGS2` holds `argc`, the executable's path padded with NULs, the arguments, and the
/// environment, which the kernel follows with strings of its own (`ptr_munge=` and the like).
#[cfg(target_os = "macos")]
fn parse(bytes: &[u8]) -> Option<Launch> {
    let argc = usize::try_from(u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?)).ok()?;
    let mut bytes = bytes.get(4..)?;
    bytes = bytes.get(bytes.iter().position(|byte| *byte == 0)?..)?;
    bytes = bytes.get(bytes.iter().position(|byte| *byte != 0)?..)?;
    let mut strings = strings(bytes).into_iter();
    let argv: Vec<String> = strings.by_ref().take(argc).collect();
    (argv.len() == argc).then(|| Launch {
        argv,
        env: strings.filter(|string| !string.is_empty()).collect(),
    })
}

/// A zombie counts as gone: a `task wait` that exited but is not reaped yet can no longer take its
/// round's result.
#[cfg(target_os = "linux")]
fn info(pid: u32) -> Option<(u32, String)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
    };
    if field("State")?.starts_with(['Z', 'X']) {
        return None;
    }
    Some((field("PPid")?.parse().ok()?, field("Name")?.to_owned()))
}

#[cfg(target_os = "macos")]
fn info(pid: u32) -> Option<(u32, String)> {
    let info = bsd_info(pid)?;
    // SAFETY: pbi_comm is a NUL-terminated C string within the array the kernel filled.
    let name = unsafe { CStr::from_ptr(info.pbi_comm.as_ptr()) };
    Some((info.pbi_ppid, name.to_string_lossy().into_owned()))
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = i32::try_from(pid).ok()?;
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is exactly `size` bytes of writable memory for one proc_bsdinfo, which
    // PROC_PIDTBSDINFO fills.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: the kernel wrote the whole struct, as the returned size shows.
    Some(unsafe { info.assume_init() })
}

/// When the process started, in Unix milliseconds, never later than it did. `None` when it is gone,
/// which a zombie is, or when a sandbox hides it.
#[cfg(target_os = "macos")]
pub fn started(pid: i64) -> Option<i64> {
    Some(start_key(pid)? / 1000)
}

/// Compare only within a server instance. Keep the kernel's precision, and on Linux avoid
/// translating ticks to a wall clock whose offset can change between observations.
pub fn start_key(pid: i64) -> Option<i64> {
    identity(pid).map(|(_, start)| start)
}

/// Parent PID and start key from one kernel read.
#[cfg(target_os = "macos")]
pub fn identity(pid: i64) -> Option<(i64, i64)> {
    let info = bsd_info(u32::try_from(pid).ok()?)?;
    let key = i64::try_from(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec).ok()?;
    Some((i64::from(info.pbi_ppid), key))
}

#[cfg(target_os = "linux")]
pub fn identity(pid: i64) -> Option<(i64, i64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The program's name, in parentheses, can hold spaces and parentheses itself.
    let (_, fields) = stat.rsplit_once(") ")?;
    if fields.starts_with(['Z', 'X']) {
        return None;
    }
    let mut fields = fields.split(' ');
    let parent = fields.nth(1)?.parse().ok()?;
    Some((parent, fields.nth(17)?.parse().ok()?))
}

/// As on macOS. Linux keeps the start in clock ticks since boot, so the result is up to a tick early
/// and moves with the wall clock.
#[cfg(target_os = "linux")]
pub fn started(pid: i64) -> Option<i64> {
    use rustix::time::{ClockId, clock_gettime};

    let ticks = start_key(pid)?;
    let per_second = i64::try_from(rustix::param::clock_ticks_per_second()).ok()?;
    // The wall clock is read first and rounded down, so that the boot never reads late.
    let wall = clock_gettime(ClockId::Realtime);
    let since_boot = clock_gettime(ClockId::Boottime);
    let booted = wall.tv_sec * 1000 + wall.tv_nsec / 1_000_000
        - (since_boot.tv_sec * 1000 + since_boot.tv_nsec / 1_000_000 + 1);
    Some(booted + ticks * 1000 / per_second)
}

pub fn parent(pid: i64) -> Option<i64> {
    info(u32::try_from(pid).ok()?).map(|(parent, _)| i64::from(parent))
}

pub fn alive(pid: i64) -> bool {
    u32::try_from(pid).is_ok_and(|pid| info(pid).is_some())
}

pub fn program_above(pid: u32) -> Option<u32> {
    above(pid, info)
}

fn above(pid: u32, info: impl Fn(u32) -> Option<(u32, String)>) -> Option<u32> {
    let mut current = info(pid)?.0;
    for _ in 0..64 {
        let (parent, name) = info(current)?;
        if !WRAPPERS.contains(&name.trim_start_matches('-')) {
            return Some(current);
        }
        current = parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn skips_shells_between_a_command_and_its_program() {
        let table = HashMap::from([
            (10, (1, "2.1.310".to_owned())),
            (20, (10, "zsh".to_owned())),
            (30, (20, "-zsh".to_owned())),
            (40, (30, "rexume".to_owned())),
        ]);
        let lookup = |pid| table.get(&pid).cloned();
        assert_eq!(above(40, lookup), Some(10));
        assert_eq!(above(10, lookup), None);
    }

    #[test]
    fn reads_this_process_and_its_parent() {
        let (parent, name) = info(std::process::id()).expect("this process is visible");
        assert!(name.starts_with("rexume"));
        assert_eq!(parent, std::os::unix::process::parent_id());
        assert!(!alive(-1));
    }

    #[test]
    fn reads_what_this_process_was_started_with() {
        let launch = launch(std::process::id()).expect("this process is visible");
        let executable = std::env::current_exe().expect("this process has an executable");
        assert!(launch.argv[0].ends_with(executable.file_name().unwrap().to_str().unwrap()));
        let path = format!(
            "PATH={}",
            std::env::var("PATH").expect("tests run with a PATH")
        );
        assert!(launch.env.contains(&path));
    }

    #[test]
    fn a_start_time_is_the_one_the_process_started_at() {
        let before = crate::store::now_ms();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("sleep starts");
        let after = crate::store::now_ms();
        let pid = i64::from(child.id());
        let started_at = started(pid);
        child.kill().expect("the child is this test's own");
        child.wait().expect("the child is reaped");
        let started_at = started_at.expect("a child is readable");
        // Linux rounds down to a clock tick of 10 ms.
        assert!((before - 20..=after).contains(&started_at));
        assert_eq!(started(pid), None);
        assert_eq!(started(-1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_kernel_buffer_splits_into_arguments_and_environment() {
        let mut bytes = 3_u32.to_ne_bytes().to_vec();
        bytes.extend_from_slice(b"/bin/agent\0\0\0agent\0\0--rc\0AWS_REGION=x\0\0ptr_munge=\0\0\0");
        let launch = parse(&bytes).unwrap();
        assert_eq!(launch.argv, ["agent", "", "--rc"]);
        assert_eq!(launch.env, ["AWS_REGION=x", "ptr_munge="]);
        for short in [&bytes[..3], &bytes[..10], &bytes[..23]] {
            assert!(parse(short).is_none());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_exited_process_is_not_alive_before_it_is_reaped() {
        let mut child = std::process::Command::new("/bin/true")
            .spawn()
            .expect("true starts");
        let pid = i64::from(child.id());
        let status = format!("/proc/{pid}/status");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !std::fs::read_to_string(&status).is_ok_and(|s| s.contains("\nState:\tZ")) {
            assert!(std::time::Instant::now() < until, "the child never exited");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!alive(pid));
        child.wait().expect("the child is reaped");
    }
}
