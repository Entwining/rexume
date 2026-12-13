use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{
    Daemon, Server, children, claude, db, query, shell_block, shell_pids, wait_until,
};

const SESSIONS: usize = 20;
const TITLE_CHANGES: usize = 50;
const IDLE: Duration = Duration::from_secs(30);
const WAIT: Duration = Duration::from_secs(60);

fn output(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn usage(pid: u32) -> (u64, f64) {
    let text = output("ps", &["-o", "rss=,time=", "-p", &pid.to_string()]);
    let fields: Vec<&str> = text.split_whitespace().collect();
    let [rss, time] = fields[..] else {
        panic!("ps -p {pid}: {text}");
    };
    let seconds = time
        .rsplit(':')
        .zip([1.0, 60.0, 3600.0])
        .map(|(part, unit)| part.parse::<f64>().unwrap() * unit)
        .sum();
    (rss.parse().unwrap(), seconds)
}

/// `top`'s MEM is the physical footprint: what the kernel charges the process, including the
/// compressed pages resident memory leaves out.
fn footprint(pid: u32) -> u64 {
    let pid = pid.to_string();
    let text = output("top", &["-l", "1", "-pid", &pid, "-stats", "pid,mem"]);
    let mem = text
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next()? == pid).then(|| fields.next())?
        })
        .unwrap_or_else(|| panic!("top -pid {pid}: {text}"));
    let digits = mem.trim_end_matches(['+', '-']);
    let (number, unit) = digits.split_at(digits.len() - 1);
    let kib = match unit {
        "B" => 1.0 / 1024.0,
        "K" => 1.0,
        "M" => 1024.0,
        "G" => 1024.0 * 1024.0,
        _ => panic!("top -pid {pid}: unknown size {mem}"),
    };
    (number.parse::<f64>().unwrap() * kib) as u64
}

fn memory(pids: &[u32]) -> Vec<(u64, u64)> {
    let mut samples: Vec<Vec<(u64, u64)>> = vec![Vec::new(); pids.len()];
    for round in 0..3 {
        if round > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        for (pid, samples) in pids.iter().zip(&mut samples) {
            samples.push((usage(*pid).0, footprint(*pid)));
        }
    }
    samples
        .into_iter()
        .map(|samples| {
            let median = |mut values: Vec<u64>| {
                values.sort_unstable();
                values[1]
            };
            (
                median(samples.iter().map(|s| s.0).collect()),
                median(samples.iter().map(|s| s.1).collect()),
            )
        })
        .collect()
}

fn idle_wakeups(pid: u32, window: Duration) -> Option<i64> {
    let (pid, window) = (pid.to_string(), window.as_secs().to_string());
    let text = output(
        "top",
        &[
            "-l",
            "2",
            "-s",
            &window,
            "-pid",
            &pid,
            "-stats",
            "pid,idlew",
        ],
    );
    let samples: Vec<i64> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next()? == pid).then(|| fields.next()?.trim_end_matches('+').parse().ok())?
        })
        .collect();
    // Only the second sample covers the window.
    samples.get(1).copied()
}

/// The log up to its last newline. The daemon only appends, so a later read extends these records
/// and their length marks where a window starts.
fn complete_log(daemon: &Daemon) -> Vec<u8> {
    let mut log = std::fs::read(&daemon.log).expect("the daemon's log");
    log.truncate(log.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
    log
}

fn adapter_calls(log: &[u8], from: usize) -> Vec<Value> {
    let text = String::from_utf8_lossy(&log[from..]);
    let mut methods = BTreeMap::<&str, (u64, u64)>::new();
    for line in text.lines() {
        let Some((method, ms)) = line.split_once("] call ").and_then(|(_, call)| {
            let (method, took) = call.rsplit_once(" took ")?;
            Some((method, took.strip_suffix(" ms")?.parse::<u64>().ok()?))
        }) else {
            continue;
        };
        let (count, max_ms) = methods.entry(method).or_default();
        *count += 1;
        *max_ms = (*max_ms).max(ms);
    }
    methods
        .into_iter()
        .map(|(method, (count, max_ms))| json!({ "method": method, "count": count, "max_ms": max_ms }))
        .collect()
}

#[test]
#[ignore = "measurement; needs a Rex server"]
#[expect(
    clippy::too_many_lines,
    reason = "a measurement reads as one fixture, its steps, and its report"
)]
fn bench() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let (bin, _) = claude::stand_in(dir.path(), "sleep 600;");
    let mut server = Server::start(dir.path(), Some(&bin));
    let gogc = std::env::var("REXUME_BENCH_GOGC").ok();
    let mut vars = vec![("RUST_LOG", "rexume=debug")];
    if let Some(gogc) = &gogc {
        vars.push(("GOGC", gogc));
    }
    let daemon = Daemon::start_with(&server, &state, &vars);
    wait_until("the daemon's first epoch", WAIT, || {
        query::<i64>(&state, "SELECT id FROM epoch")
    });
    let mut sessions = Vec::new();
    let mut panes = 0;
    for i in 0..SESSIONS {
        let cwd = dir.path().join(format!("s{i}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let created = server.call(
            "session.create",
            &json!({ "label": format!("s{i}"), "initial_windows": [{ "layout": { "split": { "direction": "horizontal",
                "ratio": 0.5, "before": shell_block("a", &cwd), "after": { "split": { "direction": "vertical",
                "ratio": 0.5, "before": shell_block("b", &cwd), "after": shell_block("c", &cwd) } } } } }] }),
        );
        let session = created["session_id"].as_str().unwrap().to_owned();
        let blocks = created["initial_windows"][0]["block_ids"]
            .as_array()
            .unwrap();
        panes += blocks.len();
        let first = blocks[0].as_str().unwrap().to_owned();
        let pid = shell_pids(&server, &state, &session, &[&first])[0];
        db(&state)
            .execute_batch(&format!(
                "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
                   VALUES ('claude', 'c{i}', 1, 0);
                 INSERT INTO occupant (block_lineage, runtime, native_id, pid, pid_name,
                   reported_at) VALUES ('{first}', 'claude', 'c{i}', {pid}, 'claude', 0);"
            ))
            .unwrap();
        sessions.push(session);
    }
    wait_until("every pane to be recorded", WAIT, || {
        (query::<i64>(
            &state,
            "SELECT COUNT(*) FROM block WHERE fg_pid IS NOT NULL",
        ) == Some(panes as i64))
        .then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));

    let daemon_pid = daemon.pid();
    let adapter = daemon.adapter().unwrap();
    let relay = children(adapter)
        .first()
        .map(|(pid, _)| *pid)
        .expect("the relay");

    let before = usage(daemon_pid).1;
    let wakeups = idle_wakeups(daemon_pid, IDLE);
    let idle_cpu = usage(daemon_pid).1 - before;
    let memory = memory(&[daemon_pid, adapter, relay]);

    let stop = Arc::new(AtomicBool::new(false));
    let sampler = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            // A child's name changes when it execs; keep one row per PID with the last name.
            let mut seen = BTreeMap::new();
            while !stop.load(Ordering::Relaxed) {
                seen.extend(children(daemon_pid));
                std::thread::sleep(Duration::from_millis(5));
            }
            seen.into_iter()
                .map(|(pid, name)| json!({ "pid": pid, "name": name }))
                .collect::<Vec<_>>()
        })
    };

    let titles_from = complete_log(&daemon).len();
    let sent = server
        .cli()
        .args(["send", "-s", &sessions[0], "-b"])
        .arg(server.call("session.view", &json!({ "session_id": sessions[0] }))["windows"][0]["layers"][0]["blocks"][1]["block_id"].as_str().unwrap())
        .arg(format!("for i in $(seq {TITLE_CHANGES}); do printf '\\033]0;t%s\\007' $i; sleep 0.02; done\n"))
        .status()
        .unwrap();
    assert!(sent.success(), "rex send: {sent}");
    std::thread::sleep(Duration::from_secs(3));
    let title_calls = adapter_calls(&complete_log(&daemon), titles_from);

    server.kill();
    wait_until("the epoch to end", WAIT, || {
        query::<String>(
            &state,
            "SELECT end_reason FROM epoch WHERE end_reason IS NOT NULL",
        )
    });
    let restore_from = complete_log(&daemon).len();
    let started = Instant::now();
    server = Server::start(dir.path(), Some(&bin));
    let instance = server.instance();
    wait_until("the restore", WAIT, || {
        (query::<i64>(&state, &format!("SELECT COUNT(*) FROM restore WHERE instance_id = '{instance}' AND state = 'claimed'"))
            == Some(SESSIONS as i64))
        .then_some(())
    });
    let restore = started.elapsed();
    let restore_calls = adapter_calls(&complete_log(&daemon), restore_from);
    stop.store(true, Ordering::Relaxed);
    let daemon_children = sampler.join().unwrap();
    assert!(
        !restore_calls.is_empty(),
        "no restore calls in the daemon's log"
    );
    let rex_version = server.call("server.version", &json!({}))["rex_version"].clone();

    let totals = |measure: fn(&(u64, u64)) -> u64| {
        let [daemon, rex_do, relay] = [0, 1, 2].map(|i| measure(&memory[i]));
        json!({ "daemon": daemon, "rex_do": rex_do, "relay": relay, "total": daemon + rex_do + relay })
    };
    let report = json!({
        "rex_version": rex_version,
        "gogc": gogc,
        "idle": {
            "window_seconds": IDLE.as_secs(),
            "daemon_cpu_seconds": idle_cpu,
            "daemon_idle_wakeups": wakeups,
        },
        "memory_kib": { "rss": totals(|m| m.0), "phys_footprint": totals(|m| m.1) },
        "title_changes": { "requested": TITLE_CHANGES, "adapter_calls": title_calls },
        "daemon_children": daemon_children,
        "restore": {
            "panes": panes,
            "conversations": sessions.len(),
            "elapsed_ms": restore.as_millis(),
            "adapter_calls": restore_calls,
        },
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
