// Linux FIFO descriptors are nonblocking, including ACK reads, so a vanished
// perf process cannot leave the harness blocked indefinitely.
struct PerfControl {
    control: File,
    ack: File,
    timeout: Duration,
}
impl PerfControl {
    #[cfg(target_os = "linux")]
    fn open(a: &Args) -> Result<Option<Self>> {
        use std::os::unix::{fs::FileTypeExt, fs::OpenOptionsExt};
        let Some(control) = &a.perf_control else {
            return Ok(None);
        };
        let ack = a.perf_ack.as_ref().unwrap();
        ensure!(control != ack, "control and ack must differ");
        let open = |p: &PathBuf| -> Result<File> {
            ensure!(
                fs::metadata(p)?.file_type().is_fifo(),
                "{} must be a FIFO",
                p.display()
            );
            Ok(OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(0x800)
                .open(p)?) // Linux O_NONBLOCK
        };
        Ok(Some(Self {
            control: open(control)?,
            ack: open(ack)?,
            timeout: Duration::from_millis(a.gate_timeout_ms),
        }))
    }
    #[cfg(not(target_os = "linux"))]
    fn open(a: &Args) -> Result<Option<Self>> {
        ensure!(a.perf_control.is_none(), "perf FIFO control requires Linux");
        Ok(None)
    }
    fn command(&mut self, command: &[u8]) -> Result<()> {
        self.control.write_all(command)?;
        let start = Instant::now();
        let mut response = Vec::new();
        loop {
            let mut byte = [0];
            match self.ack.read(&mut byte) {
                Ok(1) => {
                    if byte[0] == 0 && response.is_empty() {
                        continue;
                    }
                    response.push(byte[0]);
                    ensure!(response.len() <= 256, "oversized perf ack");
                    if byte[0] == b'\n' {
                        ensure!(response == b"ack\n", "unexpected perf ack: {response:?}");
                        return Ok(());
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            ensure!(start.elapsed() < self.timeout, "perf ack timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn gates(a: &Args, ready: Value) -> Result<u64> {
    let start = Instant::now();
    if let Some(path) = &a.ready_file {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("create ready-file {} (must not exist)", path.display()))?;
        serde_json::to_writer(&mut file, &ready)?;
        file.write_all(b"\n")?;
        file.flush()?;
        let go = a.go_file.as_ref().unwrap();
        while !go.try_exists()? {
            ensure!(
                start.elapsed() < Duration::from_millis(a.gate_timeout_ms),
                "go-file timeout"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(ns(start))
}
