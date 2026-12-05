use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::mpsc::UnboundedSender;

/// Читает поток построчно до EOF (байты → lossy UTF-8) и никогда не останавливается раньше,
/// чтобы дочерний процесс не завис на заполненном пайпе.
pub async fn pump_lines<R: AsyncRead + Unpin>(r: R, tx: UnboundedSender<String>) {
    let mut br = BufReader::new(r);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match br.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let s = String::from_utf8_lossy(&buf).trim_end().to_string();
                let _ = tx.send(s);
            }
        }
    }
}

/// Скрыть консольное окно дочернего процесса в Windows.
#[cfg(windows)]
pub fn hide_window(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
pub fn hide_window(_cmd: &mut tokio::process::Command) {}
