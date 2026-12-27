use super::install::ResolvedVersion;
use super::version::*;
use crate::paths::Paths;
use crate::process::{hide_window, pump_lines};
use crate::util::split_args;
use anyhow::{anyhow, Context, Result};
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Debug, Clone)]
pub struct Account {
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: String,
    /// Корень API authlib-injector (вход через Ely.by); у офлайн-профиля `None`.
    pub authlib_root: Option<String>,
}

impl Account {
    /// Офлайн-профиль (для локальных серверов / LAN с online-mode=false).
    pub fn offline(name: &str) -> Account {
        Account {
            username: name.to_string(),
            uuid: offline_uuid(name),
            access_token: "0".into(),
            user_type: "legacy".into(),
            authlib_root: None,
        }
    }

    /// Профиль Ely.by.
    pub fn ely(a: &crate::auth::ElyAccount) -> Account {
        Account {
            username: a.username.clone(),
            uuid: a.uuid.clone(),
            access_token: a.access_token.clone(),
            user_type: "mojang".into(),
            authlib_root: Some(crate::auth::ELY_INJECTOR_ROOT.into()),
        }
    }
}

/// То же, что Java `UUID.nameUUIDFromBytes("OfflinePlayer:<name>")`.
pub fn offline_uuid(name: &str) -> String {
    let mut h = Md5::new();
    h.update(format!("OfflinePlayer:{name}").as_bytes());
    let out = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&out[..]);
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hx = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &hx[0..8], &hx[8..12], &hx[12..16], &hx[16..20], &hx[20..32])
}

pub struct LaunchOptions<'a> {
    pub paths: &'a Paths,
    pub resolved: &'a ResolvedVersion,
    pub java: &'a Path,
    pub game_dir: &'a Path,
    pub account: &'a Account,
    pub memory_mb: u32,
    pub jvm_args: &'a str,
    pub resolution: Option<(u32, u32)>,
    pub fullscreen: bool,
    /// Сразу после запуска зайти на этот сервер (адрес и порт) — «играть с другом».
    pub server: Option<(&'a str, u16)>,
}

#[derive(Debug, Clone)]
pub struct LaunchCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl LaunchCommand {
    /// Командная строка для лога, токен скрыт.
    pub fn display_redacted(&self, token: &str) -> String {
        let mut s = self.program.display().to_string();
        for a in &self.args {
            s.push(' ');
            if !token.is_empty() && token != "0" {
                // токен прячется и внутри составных аргументов (`--session token:<токен>:<uuid>`)
                s.push_str(&a.replace(token, "***"));
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

fn subst(s: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

pub fn build_command(o: &LaunchOptions) -> Result<LaunchCommand> {
    let r = o.resolved;
    let sep = if cfg!(windows) { ";" } else { ":" };
    let classpath = r
        .classpath
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let mut features = HashMap::new();
    features.insert("has_custom_resolution".to_string(), o.resolution.is_some());
    // 1.20+: вход на сервер при запуске описан в самой версии под этим признаком
    features.insert("is_quick_play_multiplayer".to_string(), o.server.is_some());
    let env = RuleEnv::current(features);

    let assets_root = o.paths.assets_dir();
    let game_assets = r.virtual_assets_dir.clone().unwrap_or_else(|| assets_root.clone());
    let (w, h) = o.resolution.unwrap_or((854, 480));

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("auth_player_name", o.account.username.clone());
    vars.insert("auth_uuid", o.account.uuid.clone());
    vars.insert("auth_access_token", o.account.access_token.clone());
    vars.insert("auth_session", format!("token:{}:{}", o.account.access_token, o.account.uuid));
    vars.insert("user_type", o.account.user_type.clone());
    vars.insert("user_properties", "{}".into());
    vars.insert("clientid", "0".into());
    vars.insert("auth_xuid", "0".into());
    vars.insert("version_name", r.id.clone());
    vars.insert("version_type", r.json.kind.clone().unwrap_or_else(|| "release".into()));
    vars.insert("game_directory", o.game_dir.to_string_lossy().to_string());
    vars.insert("assets_root", assets_root.to_string_lossy().to_string());
    vars.insert("game_assets", game_assets.to_string_lossy().to_string());
    vars.insert("assets_index_name", r.assets_index_id.clone());
    vars.insert("natives_directory", r.natives_dir.to_string_lossy().to_string());
    vars.insert("launcher_name", "Ferrum".into());
    vars.insert("launcher_version", env!("CARGO_PKG_VERSION").into());
    vars.insert("classpath", classpath.clone());
    vars.insert("classpath_separator", sep.into());
    vars.insert("library_directory", o.paths.libraries_dir().to_string_lossy().to_string());
    vars.insert("resolution_width", w.to_string());
    vars.insert("resolution_height", h.to_string());
    if let Some((host, port)) = o.server {
        vars.insert("quickPlayMultiplayer", format!("{host}:{port}"));
    }

    let mut args: Vec<String> = vec![
        format!("-Xmx{}M", o.memory_mb),
        format!("-Xms{}M", o.memory_mb.min(512)),
    ];
    args.extend(split_args(o.jvm_args));
    if let Some((file, arg)) = &r.log_config {
        args.push(arg.replace("${path}", &file.to_string_lossy()));
    }
    if let Some(a) = &r.json.arguments {
        args.extend(resolve_args(&a.jvm, &env).into_iter().map(|s| subst(&s, &vars)));
    }
    if !args.iter().any(|a| a.starts_with("-Djava.library.path")) {
        args.push(format!("-Djava.library.path={}", r.natives_dir.display()));
    }
    if !args.iter().any(|a| a == "-cp" || a == "-classpath") {
        args.push("-cp".into());
        args.push(classpath);
    }

    let main = r
        .json
        .main_class
        .clone()
        .ok_or_else(|| anyhow!("{}", crate::tf!("у версии {} нет mainClass", r.id)))?;
    args.push(main);

    let mut game: Vec<String> = if let Some(a) = &r.json.arguments {
        resolve_args(&a.game, &env)
    } else if let Some(m) = &r.json.minecraft_arguments {
        m.split_whitespace().map(|s| s.to_string()).collect()
    } else {
        return Err(anyhow!("{}", crate::tf!("у версии {} нет аргументов запуска", r.id)));
    };
    game = game.into_iter().map(|s| subst(&s, &vars)).collect();
    if r.json.arguments.is_none() {
        if let Some((w, h)) = o.resolution {
            game.extend(["--width".into(), w.to_string(), "--height".into(), h.to_string()]);
        }
    }
    if o.fullscreen {
        game.push("--fullscreen".into());
    }
    if let Some((host, port)) = o.server {
        if !game.iter().any(|a| a == "--quickPlayMultiplayer") {
            // до 1.20 игра понимает только эти два аргумента
            game.extend(["--server".into(), host.to_string(), "--port".into(), port.to_string()]);
        }
    }
    args.extend(game);

    Ok(LaunchCommand { program: o.java.to_path_buf(), args, cwd: o.game_dir.to_path_buf() })
}

pub struct GameProcess {
    pub child: tokio::process::Child,
    pub lines: tokio::sync::mpsc::UnboundedReceiver<String>,
}

/// Запуск игры; stdout/stderr приходят построчно в `lines`. Вызывать внутри tokio-рантайма.
pub fn spawn(cmd: &LaunchCommand) -> Result<GameProcess> {
    std::fs::create_dir_all(&cmd.cwd)?;
    let mut c = tokio::process::Command::new(&cmd.program);
    c.args(&cmd.args)
        .current_dir(&cmd.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut c);
    let mut child = c
        .spawn()
        .with_context(|| crate::tf!("не удалось запустить {}", cmd.program.display()))?;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    if let Some(out) = child.stdout.take() {
        tokio::spawn(pump_lines(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(pump_lines(err, tx.clone()));
    }
    Ok(GameProcess { child, lines: rx })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_matches_java() {
        // известное значение для "Notch" в офлайн-режиме
        assert_eq!(offline_uuid("Notch"), "b50ad385-829d-3141-a216-7e7d7539ba7f");
    }

    #[test]
    fn joins_server_on_start_old_and_new_versions() {
        let paths = Paths { root: std::env::temp_dir().join("ferrum-launch-test") };
        let account = Account::offline("Me");
        let command = |json: &str, server: Option<(&str, u16)>| {
            let resolved = ResolvedVersion {
                id: "v".into(),
                base_id: "v".into(),
                json: serde_json::from_str(json).unwrap(),
                client_jar: "c.jar".into(),
                classpath: vec![],
                natives_dir: "n".into(),
                assets_index_id: "1".into(),
                virtual_assets_dir: None,
                log_config: None,
                required_java: 17,
            };
            let o = LaunchOptions {
                paths: &paths,
                resolved: &resolved,
                java: Path::new("java"),
                game_dir: Path::new("g"),
                account: &account,
                memory_mb: 1024,
                jvm_args: "",
                resolution: None,
                fullscreen: false,
                server,
            };
            build_command(&o).unwrap().args.join(" ")
        };
        let new = r#"{"id":"1.20.1","type":"release","mainClass":"M","libraries":[],"arguments":{"jvm":[],"game":["--username","${auth_player_name}",
            {"rules":[{"action":"allow","features":{"is_quick_play_multiplayer":true}}],"value":["--quickPlayMultiplayer","${quickPlayMultiplayer}"]}]}}"#;
        let old = r#"{"id":"1.12.2","type":"release","mainClass":"M","libraries":[],"minecraftArguments":"--username ${auth_player_name}"}"#;

        let a = command(new, Some(("127.0.0.1", 4321)));
        assert!(a.ends_with("M --username Me --quickPlayMultiplayer 127.0.0.1:4321"), "{a}");
        let a = command(old, Some(("127.0.0.1", 4321)));
        assert!(a.ends_with("M --username Me --server 127.0.0.1 --port 4321"), "{a}");
        // обычный запуск не меняется
        assert!(command(new, None).ends_with("M --username Me"));
        assert!(command(old, None).ends_with("M --username Me"));
    }

    #[test]
    fn substitution() {
        let mut v = HashMap::new();
        v.insert("a", "X".to_string());
        assert_eq!(subst("--p ${a} ${b}", &v), "--p X ${b}");
    }
}
