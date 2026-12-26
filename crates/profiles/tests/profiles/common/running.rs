use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use sabotenic_proto::Pubkey;
use tempfile::TempDir;

use super::{FakeSource, PATIENCE, next, trusted_pem};

const BINARY: &str = env!("CARGO_BIN_EXE_sabotenic-profiles");

pub struct Running {
    process: Child,
    log: Receiver<String>,
    socket: PathBuf,
}

impl Running {
    pub fn start(dir: &TempDir, sources: &[&FakeSource], extra: &str) -> Self {
        let mut running = Self::start_without_waiting(dir, sources, extra);
        running.wait_for_line("started waiting for notices");
        running
    }

    pub fn start_without_waiting(dir: &TempDir, sources: &[&FakeSource], extra: &str) -> Self {
        let dir = dir.path();
        std::fs::write(dir.join("authority.pem"), trusted_pem()).unwrap();
        std::fs::write(dir.join("profiles.toml"), settings(dir, sources, extra)).unwrap();
        let mut process = Command::new(BINARY)
            .args(["--config", "profiles.toml"])
            .current_dir(dir)
            .env("SSL_CERT_FILE", "authority.pem")
            .env_remove("SSL_CERT_DIR")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = BufReader::new(process.stderr.take().unwrap());
        let (sender, log) = mpsc::channel();
        thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Self {
            process,
            log,
            socket: dir.join("wanted.sock"),
        }
    }

    pub fn notify(&self, pubkeys: &[Pubkey]) {
        self.notify_bytes(&pubkeys.concat());
    }

    pub fn notify_bytes(&self, notice: &[u8]) {
        let sender = UnixDatagram::unbound().unwrap();
        sender.send_to(notice, &self.socket).unwrap();
    }

    pub fn wait_for_line(&mut self, part: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        let mut earlier = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.log.recv_timeout(remaining) {
                Ok(line) if line.contains(part) => return line,
                Ok(line) => earlier.push(line),
                Err(_) => panic!("ログに {part:?} が無い: {earlier:#?}"),
            }
        }
    }

    pub fn next_line(&mut self) -> String {
        next(&self.log)
    }

    pub fn ask_to_stop(&self, signal: &str) {
        let sent = Command::new("kill")
            .args([signal, &self.process.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }

    pub fn wait(&mut self) -> (ExitStatus, Vec<String>) {
        let status = wait_at_most(&mut self.process);
        (status, self.log.iter().collect())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn wait_at_most(process: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(status) = process.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "期限までに終了しない");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn settings(dir: &Path, sources: &[&FakeSource], extra: &str) -> String {
    let sources: String = sources
        .iter()
        .map(|source| format!("[[sources]]\nurl = \"{}\"\n", source.url_text()))
        .collect();
    let (wanted, relay) = (dir.join("wanted.sock"), dir.join("relay.sock"));
    let (wanted, relay) = (wanted.display(), relay.display());
    format!(
        "{sources}[wanted]\nsocket = \"unix:{wanted}\"\n[relay]\naddress = \"unix:{relay}\"\n{extra}"
    )
}

pub fn run_to_end(dir: &TempDir, args: &[&str]) -> (Option<i32>, String, String) {
    let mut process = Command::new(BINARY)
        .args(args)
        .current_dir(dir.path())
        .env("SSL_CERT_FILE", "authority.pem")
        .env_remove("SSL_CERT_DIR")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_at_most(&mut process);
    let mut texts = [String::new(), String::new()];
    let [out, err] = &mut texts;
    process.stdout.take().unwrap().read_to_string(out).unwrap();
    process.stderr.take().unwrap().read_to_string(err).unwrap();
    let [out, err] = texts;
    (status.code(), out, err)
}
