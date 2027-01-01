//! Finds the ports on which the programs of a tab wait for connections. That is how a web server
//! under development shows up, without anybody having to tell where it is.

use std::mem;

const PROC_TTY_ONLY: u32 = 3;
const PROC_PPID_ONLY: u32 = 6;
/// `struct socket_fdinfo` from `sys/proc_info.h`, of which only three numbers matter here.
const SOCKET_INFO: i32 = 3;
const SOCKET_SIZE: usize = 792;
const KIND: usize = 256;
const PORT: usize = 268;
const STATE: usize = 344;
const KIND_TCP: i32 = 2;
const STATE_LISTEN: i32 = 1;
const FILE_IS_SOCKET: u32 = 2;

/// From here on the system hands out ports to programs that do not care which one they get. Nobody
/// opens those by hand.
const RANDOM: u16 = 49_152;
/// The debugger of Node.js, which is not a page.
const DEBUGGER: u16 = 9229;

/// Ports of the shell and of everything that was started in it, lowest first. Programs of other
/// users keep theirs secret.
pub fn listening(shell: i32) -> Vec<u16> {
    let mut ports: Vec<u16> = processes(shell).into_iter().flat_map(ports_of).collect();
    ports.retain(|p| *p < RANDOM && *p != DEBUGGER);
    ports.sort_unstable();
    // The same server often listens for IPv4 and IPv6 separately.
    ports.dedup();
    ports
}

/// Everything on the same terminal, and what was started from there without one.
fn processes(shell: i32) -> Vec<i32> {
    let mut found = vec![shell];
    if let Some(terminal) = terminal(shell) {
        found.extend(list(PROC_TTY_ONLY, terminal));
    }
    found.sort_unstable();
    found.dedup();
    let mut next = 0;
    while let Some(parent) = found.get(next).copied() {
        for child in list(PROC_PPID_ONLY, parent as u32) {
            if !found.contains(&child) {
                found.push(child);
            }
        }
        next += 1;
    }
    found
}

fn terminal(pid: i32) -> Option<u32> {
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = mem::size_of_val(&info) as i32;
    let out = (&raw mut info).cast();
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, out, size) };
    (got == size && info.e_tdev != u32::MAX).then_some(info.e_tdev)
}

fn list(kind: u32, value: u32) -> Vec<i32> {
    let ask = |pids: &mut [i32]| {
        let size = mem::size_of_val(pids) as i32;
        let used = unsafe { libc::proc_listpids(kind, value, pids.as_mut_ptr().cast(), size) };
        used.max(0) as usize / mem::size_of::<i32>()
    };
    let room = unsafe { libc::proc_listpids(kind, value, std::ptr::null_mut(), 0) };
    let mut pids = vec![0; room.max(0) as usize / mem::size_of::<i32>()];
    loop {
        let count = ask(&mut pids);
        // If it is full, there are more by now.
        if count < pids.len() || pids.is_empty() {
            pids.truncate(count);
            break;
        }
        pids.resize(count * 2, 0);
    }
    pids.retain(|p| *p > 0);
    pids
}

fn ports_of(pid: i32) -> Vec<u16> {
    let empty = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    let each = mem::size_of_val(&empty);
    let ask = |files: &mut [libc::proc_fdinfo]| {
        let size = mem::size_of_val(files) as i32;
        let out = files.as_mut_ptr().cast();
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, out, size) }
    };
    let room =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let mut files = vec![empty; room.max(0) as usize / each];
    let used = ask(&mut files).max(0) as usize / each;
    files.truncate(used);
    files
        .iter()
        .filter(|f| f.proc_fdtype == FILE_IS_SOCKET)
        .filter_map(|f| port_of(pid, f.proc_fd))
        .collect()
}

/// The port of a socket that waits for connections.
fn port_of(pid: i32, file: i32) -> Option<u16> {
    let mut info = [0u8; SOCKET_SIZE];
    let out = info.as_mut_ptr().cast();
    let got = unsafe { libc::proc_pidfdinfo(pid, file, SOCKET_INFO, out, SOCKET_SIZE as i32) };
    let number = |at: usize| i32::from_ne_bytes(info[at..at + 4].try_into().expect("four bytes"));
    let waits =
        got as usize == SOCKET_SIZE && number(KIND) == KIND_TCP && number(STATE) == STATE_LISTEN;
    waits.then(|| u16::from_be_bytes([info[PORT], info[PORT + 1]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv6Addr, TcpListener, TcpStream};

    #[test]
    fn finds_servers_and_nothing_else() {
        let me = std::process::id() as i32;
        // Any port that is free, but not one of those the system hands out.
        let bind = || {
            let mut ports = (20_000..30_000).filter(|p| p % 7 == me as u16 % 7);
            ports.find_map(|p| Some((p, TcpListener::bind(("127.0.0.1", p)).ok()?)))
        };
        let (port, server) = bind().unwrap();
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _connection = server.accept().unwrap();
        let same = TcpListener::bind((Ipv6Addr::LOCALHOST, port));
        let random = TcpListener::bind("127.0.0.1:0").unwrap();
        let random = random.local_addr().unwrap().port();
        let found = listening(me);
        assert_eq!(found.iter().filter(|p| **p == port).count(), 1);
        assert!(random < RANDOM || !found.contains(&random));
        drop((server, same));
        assert!(
            !listening(me).contains(&port),
            "only the connection is left"
        );
    }

    #[test]
    fn finds_what_was_started_without_a_terminal() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .unwrap();
        assert!(processes(std::process::id() as i32).contains(&(child.id() as i32)));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(listening(-1), []);
    }

    #[test]
    fn finds_all_of_very_many() {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        let script = "i=0; while [ $i -lt 300 ]; do sleep 20 & i=$((i+1)); done; echo; wait";
        let mut shell = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = shell.id() as i32;
        shell.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        let found = list(PROC_PPID_ONLY, group as u32).len();
        unsafe { libc::kill(-group, libc::SIGKILL) };
        shell.wait().unwrap();
        assert_eq!(found, 300);
    }
}
