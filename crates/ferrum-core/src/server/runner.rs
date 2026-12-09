use crate::tf;
use crate::process::{hide_window, pump_lines};
use crate::util::split_args;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    Line(String),
    Exited(Option<i32>),
}

/// Запущенный сервер: события консоли + отправка команд.
pub struct ServerHandle {
    pub events: mpsc::UnboundedReceiver<ServerEvent>,
    cmd_tx: mpsc::UnboundedSender<String>,
    kill_tx: Option<oneshot::Sender<()>>,
}

impl ServerHandle {
    pub fn send(&self, command: &str) {
        let _ = self.cmd_tx.send(command.to_string());
    }
    /// Мягкая остановка командой `stop`.
    pub fn stop(&self) {
        self.send("stop");
    }
    /// Жёсткая остановка процесса.
    pub fn kill(&mut self) {
        if let Some(k) = self.kill_tx.take() {
            let _ = k.send(());
        }
    }
}

/// Запускает `java -Xmx… <jvm_args> <launch_args>` в папке сервера. Вызывать внутри tokio-рантайма.
pub fn start(dir: &Path, java: &Path, memory_mb: u32, jvm_args: &str, launch_args: &[String]) -> Result<ServerHandle> {
    let mut cmd = tokio::process::Command::new(java);
    cmd.arg(format!("-Xmx{memory_mb}M"))
        .arg(format!("-Xms{}M", memory_mb.min(512)))
        .args(split_args(jvm_args))
        .args(launch_args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);
    let mut child = cmd.spawn().with_context(|| tf!("не удалось запустить {}", java.display()))?;

    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<ServerEvent>();
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
    let (kill_tx, mut kill_rx) = oneshot::channel::<()>();

    let mut stdin = child.stdin.take();
    tokio::spawn(async move {
        while let Some(c) = cmd_rx.recv().await {
            let Some(w) = stdin.as_mut() else { break };
            if w.write_all(format!("{c}\n").as_bytes()).await.is_err() || w.flush().await.is_err() {
                break;
            }
        }
    });

    let h_out = child.stdout.take().map(|o| tokio::spawn(pump_lines(o, line_tx.clone())));
    let h_err = child.stderr.take().map(|e| tokio::spawn(pump_lines(e, line_tx.clone())));
    drop(line_tx);

    let ev_fwd = ev_tx.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(l) = line_rx.recv().await {
            let _ = ev_fwd.send(ServerEvent::Line(l));
        }
    });

    tokio::spawn(async move {
        let status = tokio::select! {
            s = child.wait() => s,
            _ = &mut kill_rx => {
                let _ = child.kill().await;
                child.wait().await
            }
        };
        if let Some(h) = h_out {
            let _ = h.await;
        }
        if let Some(h) = h_err {
            let _ = h.await;
        }
        let _ = forwarder.await;
        let _ = ev_tx.send(ServerEvent::Exited(status.ok().and_then(|s| s.code())));
    });

    Ok(ServerHandle { events: ev_rx, cmd_tx, kill_tx: Some(kill_tx) })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn console_roundtrip_and_stop() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fakejava");
        std::fs::write(&fake, "#!/bin/sh\necho started\nwhile read l; do echo got:$l; [ \"$l\" = stop ] && exit 3; done\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut h = start(&dir, &fake, 1024, "-Dx=1", &["nogui".to_string()]).unwrap();
        h.send("list");
        h.stop();
        let mut lines = vec![];
        let mut code = None;
        while let Some(e) = h.events.recv().await {
            match e {
                ServerEvent::Line(l) => lines.push(l),
                ServerEvent::Exited(c) => {
                    code = c;
                    break;
                }
            }
        }
        assert_eq!(lines, vec!["started", "got:list", "got:stop"]);
        assert_eq!(code, Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
