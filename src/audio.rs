//! Bounded asynchronous FFmpeg output, with a nonblocking mixer-side reader.
use std::{
    io::{self, Read},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, sync::mpsc};

const FRAME: usize = 960 * 2 * 4;
const STALL: Duration = Duration::from_secs(30);
pub type Terminal = Arc<Mutex<Option<Result<(), String>>>>;

pub struct BufferedAudio {
    frames: mpsc::Receiver<Vec<u8>>,
    terminal: Terminal,
    frame: Vec<u8>,
    cursor: usize,
    last_data: Instant,
    last_read: Instant,
}

impl Read for BufferedAudio {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let now = Instant::now();
        // No mixer reads while paused: do not count that time against the stall deadline.
        if now.duration_since(self.last_read) > Duration::from_secs(1) {
            self.last_data = now;
        }
        self.last_read = now;
        if self.cursor == self.frame.len() {
            match self.frames.try_recv() {
                Ok(frame) => {
                    self.frame = frame;
                    self.cursor = 0;
                    self.last_data = now;
                }
                Err(mpsc::error::TryRecvError::Empty) => {
                    if now.duration_since(self.last_data) >= STALL {
                        let error = "FFmpeg audio stalled".to_owned();
                        *self.terminal.lock().unwrap() = Some(Err(error.clone()));
                        return Err(io::Error::new(io::ErrorKind::TimedOut, error));
                    }
                    self.frame.fill(0);
                    self.cursor = 0;
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    return match self.terminal.lock().unwrap().as_ref() {
                        Some(Err(e)) => Err(io::Error::other(e.clone())),
                        _ => Ok(0),
                    };
                }
            }
        }
        let n = out.len().min(self.frame.len() - self.cursor);
        out[..n].copy_from_slice(&self.frame[self.cursor..self.cursor + n]);
        self.cursor += n;
        Ok(n)
    }
}

impl BufferedAudio {
    pub fn terminal(&self) -> Terminal {
        self.terminal.clone()
    }
}

pub fn spawn(executable: &str, url: &str) -> io::Result<BufferedAudio> {
    let mut child = tokio::process::Command::new(executable)
        .args([
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_delay_max",
            "5",
            "-i",
            url,
            "-vn",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel(50);
    let terminal: Terminal = Arc::new(Mutex::new(None));
    let result = terminal.clone();
    tokio::spawn(async move {
        let mut stderr_task = tokio::spawn(async move {
            let mut tail = Vec::new();
            let mut buf = [0; 1024];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > 2048 {
                    tail.drain(..tail.len() - 2048);
                }
            }
            tail
        });
        let mut failure = None;
        loop {
            let mut frame = vec![0; FRAME];
            let mut offset = 0;
            while offset < FRAME {
                let read = tokio::select! { _ = tx.closed() => { let _ = child.kill().await; let _ = child.wait().await; stderr_task.abort(); return; }, r = stdout.read(&mut frame[offset..]) => r };
                match read {
                    Ok(0) => break,
                    Ok(n) => offset += n,
                    Err(e) => {
                        failure = Some(e.to_string());
                        break;
                    }
                }
            }
            if offset > 0 && tx.send(frame).await.is_err() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return;
            }
            if offset < FRAME {
                break;
            }
        }
        let status = tokio::select! { _ = tx.closed() => { let _ = child.kill().await; let _ = child.wait().await; stderr_task.abort(); return; }, status = tokio::time::timeout(Duration::from_secs(15), child.wait()) => match status { Ok(s) => s, Err(_) => { let _ = child.kill().await; let _ = child.wait().await; Err(io::Error::new(io::ErrorKind::TimedOut, "FFmpeg did not exit")) } } };
        let tail = match tokio::time::timeout(Duration::from_millis(100), &mut stderr_task).await {
            Ok(Ok(tail)) => tail,
            _ => {
                stderr_task.abort();
                Vec::new()
            }
        };
        let status = match (failure, status) {
            (Some(e), _) => Err(e),
            (None, Ok(s)) if s.success() => Ok(()),
            (None, Ok(s)) => {
                let detail = String::from_utf8_lossy(&tail);
                if !detail.trim().is_empty() {
                    log::error!("FFmpeg stderr: {}", detail.trim());
                }
                Err(format!("FFmpeg exited with {s}"))
            }
            (None, Err(e)) => Err(e.to_string()),
        };
        *result.lock().unwrap() = Some(status);
    });
    let now = Instant::now();
    Ok(BufferedAudio {
        frames: rx,
        terminal,
        frame: vec![0; FRAME],
        cursor: FRAME,
        last_data: now,
        last_read: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use songbird::input::{
        codecs::{get_codec_registry, get_probe},
        Input, LiveInput, RawAdapter,
    };
    use symphonia_core::{audio::AudioBufferRef, io::ReadOnlySource};

    #[test]
    fn songbird_decodes_stereo_f32_packet() {
        let bytes: Vec<u8> = [0.25f32, -0.5]
            .into_iter()
            .cycle()
            .take(1920)
            .flat_map(f32::to_le_bytes)
            .collect();
        let input: Input =
            RawAdapter::new(ReadOnlySource::new(std::io::Cursor::new(bytes)), 48_000, 2).into();
        let Input::Live(live, _) = input else {
            panic!("expected live input")
        };
        let mut live = live.promote(get_codec_registry(), get_probe()).unwrap();
        let LiveInput::Parsed(ref mut parsed) = live else {
            panic!("expected parsed input")
        };
        let packet = parsed.format.next_packet().unwrap();
        match parsed.decoder.decode(&packet).unwrap() {
            AudioBufferRef::F32(audio) => {
                use symphonia_core::audio::Signal;
                assert_eq!(audio.spec().rate, 48_000);
                assert_eq!(audio.chan(0)[0], 0.25);
                assert_eq!(audio.chan(1)[0], -0.5);
            }
            _ => panic!("expected f32 audio"),
        }
    }

    #[tokio::test]
    async fn buffered_reader_reports_eof_and_child_failure() {
        let mut ok = spawn("/usr/bin/true", "ignored").unwrap();
        let mut failed = spawn("/usr/bin/false", "ignored").unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while ok.terminal.lock().unwrap().is_none() || failed.terminal.lock().unwrap().is_none()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut bytes = [0; 8];
        assert_eq!(ok.read(&mut bytes).unwrap(), 0);
        assert!(failed.read(&mut bytes).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_source_kills_and_reaps_producer() {
        use std::os::unix::fs::PermissionsExt;
        let unique = format!(
            "meep-audio-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("producer");
        let pid_path = dir.join("pid");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$$\" > '{}'\nexec /bin/sleep 30\n",
                pid_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let audio = spawn(script.to_str().unwrap(), "ignored").unwrap();
        let pid = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&pid_path) {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(audio);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if !std::process::Command::new("/bin/kill")
                    .args(["-0", &pid])
                    .stderr(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn underrun_returns_silence_without_false_eof() {
        let (tx, rx) = mpsc::channel(1);
        let now = Instant::now();
        let mut source = BufferedAudio {
            frames: rx,
            terminal: Arc::new(Mutex::new(None)),
            frame: vec![0; FRAME],
            cursor: FRAME,
            last_data: now,
            last_read: now,
        };
        let mut bytes = [1; 8];
        assert_eq!(source.read(&mut bytes).unwrap(), 8);
        assert_eq!(bytes, [0; 8]);
        tx.try_send(vec![7; FRAME]).unwrap();
        let mut rest = vec![1; FRAME - 8];
        assert_eq!(source.read(&mut rest).unwrap(), FRAME - 8);
        assert!(rest.iter().all(|b| *b == 0));
        assert_eq!(source.read(&mut bytes).unwrap(), 8);
        assert_eq!(bytes, [7; 8]);
    }
}
