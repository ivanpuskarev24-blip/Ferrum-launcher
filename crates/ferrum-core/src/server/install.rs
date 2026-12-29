use crate::i18n::tr;
use crate::tf;
use super::cores::ServerCore;
use super::{data_dir, ServerEntry};
use crate::http;
use crate::loaders::forge;
use crate::loaders::Loader;
use crate::mojang::install;
use crate::mojang::manifest::VersionManifest;
use crate::paths::Paths;
use crate::process::hide_window;
use crate::progress::SharedProgress;
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Какая Java нужна для серверной версии Minecraft.
pub async fn required_java(paths: &Paths, c: &reqwest::Client, manifest: Option<&VersionManifest>, mc: &str) -> Result<u32> {
    Ok(install::resolve(paths, c, manifest, mc).await?.0.required_java())
}

async fn vanilla_server_jar(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    mc: &str,
    dest: &Path,
    progress: &SharedProgress,
) -> Result<()> {
    let (json, _) = install::resolve(paths, c, manifest, mc).await?;
    let d = json
        .downloads
        .and_then(|d| d.server)
        .ok_or_else(|| anyhow!("{}", tf!("у версии {} нет серверного jar (до 1.2.5 его не было)", mc)))?;
    http::download_file(c, &d.url, dest, d.sha1.as_deref(), Some(progress)).await
}

#[derive(Deserialize)]
struct PaperBuildInfo {
    downloads: PaperDownloads,
}
#[derive(Deserialize)]
struct PaperDownloads {
    application: PaperApp,
}
#[derive(Deserialize)]
struct PaperApp {
    name: String,
}
#[derive(Deserialize)]
struct PaperBuilds {
    builds: Vec<u32>,
}
#[derive(Deserialize)]
struct QuiltInstaller {
    version: String,
    url: String,
}

/// Самый новый установщик Quilt из списка метаданных (новые первыми).
fn pick_quilt_installer(list: &[QuiltInstaller]) -> Option<&QuiltInstaller> {
    list.iter()
        .find(|i| {
            let version = i.version.to_ascii_lowercase();
            !version.contains("beta") && !version.contains("alpha")
        })
        .or(list.first())
}

/// Аргументы установщика Quilt для сервера: файл `quilt-server-launch.jar` появится в `dir`.
fn quilt_install_args(installer: &Path, mc: &str, loader_version: &str, dir: &Path) -> Vec<String> {
    vec![
        "-jar".into(),
        installer.to_string_lossy().to_string(),
        "install".into(),
        "server".into(),
        mc.into(),
        loader_version.into(),
        "--download-server".into(),
        format!("--install-dir={}", dir.display()),
    ]
}

#[derive(Deserialize)]
struct FabricInstaller {
    version: String,
    #[serde(default)]
    stable: bool,
}

/// Скачивает/устанавливает ядро в папку сервера.
pub async fn install_server(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    java: &Path,
    entry: &ServerEntry,
    download_concurrency: usize,
    progress: &SharedProgress,
) -> Result<()> {
    let dir = data_dir(paths, &entry.id);
    std::fs::create_dir_all(dir.join("mods"))?;
    let mc = entry.mc_version.as_str();
    progress.set_label(&tf!("Установка сервера {}", entry.core.info().name));
    match entry.core {
        ServerCore::Vanilla => {
            vanilla_server_jar(paths, c, manifest, mc, &dir.join("server.jar"), progress).await?;
        }
        ServerCore::Paper => {
            let build = match &entry.core_version {
                Some(b) => b.clone(),
                None => {
                    let r: PaperBuilds = http::get_json(c, &format!("https://api.papermc.io/v2/projects/paper/versions/{mc}")).await?;
                    r.builds.last().ok_or_else(|| anyhow!("{}", tf!("для Paper нет сборок {}", mc)))?.to_string()
                }
            };
            let base = format!("https://api.papermc.io/v2/projects/paper/versions/{mc}/builds/{build}");
            let info: PaperBuildInfo = http::get_json(c, &base).await?;
            let url = format!("{base}/downloads/{}", info.downloads.application.name);
            http::download_file(c, &url, &dir.join("server.jar"), None, Some(progress)).await?;
        }
        ServerCore::Purpur => {
            let build = entry.core_version.clone().unwrap_or_else(|| "latest".into());
            let url = format!("https://api.purpurmc.org/v2/purpur/{mc}/{build}/download");
            http::download_file(c, &url, &dir.join("server.jar"), None, Some(progress)).await?;
        }
        ServerCore::Fabric => {
            let lv = match &entry.core_version {
                Some(v) => v.clone(),
                None => crate::loaders::list_loader_versions(c, Loader::Fabric, mc)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("{}", tf!("для Fabric нет загрузчика под {}", mc)))?,
            };
            let installers: Vec<FabricInstaller> = http::get_json(c, "https://meta.fabricmc.net/v2/versions/installer").await?;
            let inst = installers
                .iter()
                .find(|i| i.stable)
                .or(installers.first())
                .ok_or_else(|| anyhow!("{}", tr("не найден установщик Fabric")))?;
            let url = format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{lv}/{}/server/jar", inst.version);
            forge::download_valid_jar(c, &url, &dir.join("fabric-server-launch.jar"), None, Some(progress)).await?;
        }
        ServerCore::Quilt => {
            let lv = match &entry.core_version {
                Some(v) => v.clone(),
                None => crate::loaders::list_loader_versions(c, Loader::Quilt, mc)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("{}", tf!("для Quilt нет загрузчика под {}", mc)))?,
            };
            let list: Vec<QuiltInstaller> = http::get_json(c, "https://meta.quiltmc.org/v3/versions/installer").await?;
            let inst = pick_quilt_installer(&list).ok_or_else(|| anyhow!("{}", tr("не найден установщик Quilt")))?;
            let installer = paths.cache_dir().join(format!("quilt-installer-{}.jar", inst.version));
            forge::download_valid_jar(c, &inst.url, &installer, None, Some(progress)).await?;
            progress.set_label(&tr("Установка сервера Quilt (качается игра и библиотеки)"));
            let mut cmd = tokio::process::Command::new(java);
            cmd.args(quilt_install_args(&installer, mc, &lv, &dir)).current_dir(&dir).stdin(std::process::Stdio::null());
            hide_window(&mut cmd);
            let out = tokio::time::timeout(Duration::from_secs(900), cmd.output())
                .await
                .map_err(|_| anyhow!("{}", tr("установщик Quilt завис (15 минут)")))?
                .with_context(|| tf!("не удалось запустить Java: {}", java.display()))?;
            if !out.status.success() || !forge::is_valid_jar(&dir.join("quilt-server-launch.jar")) {
                let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                let tail: Vec<&str> = text.lines().rev().take(12).collect();
                bail!("{}", tf!("установщик Quilt не создал корректный JAR сервера (код {}):\n{}", format!("{:?}", out.status.code()), tail.into_iter().rev().collect::<Vec<_>>().join("\n")));
            }
        }
        ServerCore::Forge | ServerCore::NeoForge => {
            let loader = entry.core.loader().unwrap_or(Loader::Forge);
            let lv = match &entry.core_version {
                Some(v) => v.clone(),
                None => crate::loaders::list_loader_versions(c, loader, mc)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("{}", tf!("для {} нет версий под {}", loader.label(), mc)))?,
            };
            let installer = forge::download_installer(c, &paths.cache_dir(), loader, mc, &lv, Some(progress)).await?;
            if loader == Loader::Forge && forge::is_legacy(mc) {
                // старые установщики качают ванильный сервер с мёртвого адреса — кладём jar заранее
                vanilla_server_jar(paths, c, manifest, mc, &dir.join(format!("minecraft_server.{mc}.jar")), progress).await?;
            }
            forge::prefetch_libraries(c, &installer, &dir.join("libraries"), loader, download_concurrency, progress).await;
            progress.set_label(&tr("Установка сервера (может занять несколько минут)"));
            let mut cmd = tokio::process::Command::new(java);
            cmd.arg("-jar").arg(&installer).arg("--installServer").current_dir(&dir).stdin(std::process::Stdio::null());
            hide_window(&mut cmd);
            let out = tokio::time::timeout(Duration::from_secs(900), cmd.output())
                .await
                .map_err(|_| anyhow!("{}", tr("установщик завис (15 минут)")))?
                .with_context(|| tf!("не удалось запустить Java: {}", java.display()))?;
            if !out.status.success() || verify_modded_server_install(&dir).is_err() {
                let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                let tail: Vec<&str> = text.lines().rev().take(12).collect();
                bail!("{}", tf!("установщик не создал файлы сервера Forge/NeoForge (код {}):\n{}", format!("{:?}", out.status.code()), tail.into_iter().rev().collect::<Vec<_>>().join("\n")));
            }
        }
    }
    Ok(())
}

/// Не принимаем заранее скачанный vanilla server.jar за успешно установленный Forge/NeoForge.
fn verify_modded_server_install(dir: &Path) -> Result<()> {
    if let Some(args) = find_args_file(dir) {
        let path = dir.join(args);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("не удалось прочитать {}", path.display()))?;
        if text.trim().is_empty() {
            bail!("файл аргументов загрузчика пуст: {}", path.display());
        }
        return Ok(());
    }

    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if (name.starts_with("forge-") || name.starts_with("neoforge-"))
            && name.ends_with(".jar")
            && !name.contains("installer")
            && forge::is_valid_jar(&entry.path())
        {
            return Ok(());
        }
    }
    bail!("нет аргументов запуска или JAR установленного Forge/NeoForge")
}

fn find_args_file(dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "win_args.txt" } else { "unix_args.txt" };
    for vendor in ["net/minecraftforge/forge", "net/neoforged/neoforge", "net/neoforged/forge"] {
        let base = dir.join("libraries").join(vendor);
        if let Ok(rd) = std::fs::read_dir(&base) {
            for e in rd.flatten() {
                let f = e.path().join(name);
                if f.is_file() {
                    return f.strip_prefix(dir).ok().map(|p| p.to_path_buf());
                }
            }
        }
    }
    None
}

/// Аргументы запуска (после `java -Xmx…`) для уже установленного сервера.
pub fn detect_launch(dir: &Path) -> Result<Vec<String>> {
    if let Some(f) = find_args_file(dir) {
        let mut a = Vec::new();
        if dir.join("user_jvm_args.txt").is_file() {
            a.push("@user_jvm_args.txt".to_string());
        }
        a.push(format!("@{}", f.to_string_lossy().replace('\\', "/")));
        a.push("nogui".into());
        return Ok(a);
    }
    if dir.join("fabric-server-launch.jar").is_file() {
        return Ok(vec!["-jar".into(), "fabric-server-launch.jar".into(), "nogui".into()]);
    }
    if dir.join("quilt-server-launch.jar").is_file() {
        return Ok(vec!["-jar".into(), "quilt-server-launch.jar".into(), "nogui".into()]);
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut forge_jars: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("forge-") && n.ends_with(".jar") && !n.contains("installer"))
            .collect();
        forge_jars.sort();
        if let Some(j) = forge_jars.pop() {
            return Ok(vec!["-jar".into(), j, "nogui".into()]);
        }
    }
    if dir.join("server.jar").is_file() {
        return Ok(vec!["-jar".into(), "server.jar".into(), "nogui".into()]);
    }
    bail!("{}", tr("в папке сервера нет файлов для запуска — сначала выполните установку"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quilt_installer_choice_and_args() {
        let list: Vec<QuiltInstaller> = serde_json::from_str(
            r#"[{"url":"https://maven/q-0.10.0-beta.1.jar","maven":"x","version":"0.10.0-beta.1"},{"url":"https://maven/q-0.9.1.jar","maven":"x","version":"0.9.1"}]"#,
        )
        .unwrap();
        assert_eq!(pick_quilt_installer(&list).unwrap().version, "0.9.1");
        assert_eq!(pick_quilt_installer(&list[..1]).unwrap().version, "0.10.0-beta.1"); // других нет — берём что есть
        let a = quilt_install_args(Path::new("/c/q.jar"), "1.20.1", "0.26.0", Path::new("/s"));
        assert_eq!(a[2..6], ["install", "server", "1.20.1", "0.26.0"]);
        assert!(a.contains(&"--download-server".to_string()) && a.contains(&"--install-dir=/s".to_string()));
    }


    #[test]
    fn modded_server_validation_does_not_accept_vanilla_jar_alone() {
        let dir = std::env::temp_dir().join(format!("ferrum-verify-server-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.jar"), b"vanilla only").unwrap();
        assert!(verify_modded_server_install(&dir).is_err());

        let args = dir.join("libraries/net/neoforged/forge/1.20.1-47.1.106");
        std::fs::create_dir_all(&args).unwrap();
        let name = if cfg!(windows) { "win_args.txt" } else { "unix_args.txt" };
        std::fs::write(args.join(name), b"-p libraries\n").unwrap();
        assert!(verify_modded_server_install(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_detection_priority() {
        let d = std::env::temp_dir().join(format!("ferrum-test-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(detect_launch(&d).is_err());
        std::fs::write(d.join("server.jar"), b"x").unwrap();
        assert_eq!(detect_launch(&d).unwrap(), vec!["-jar", "server.jar", "nogui"]);
        std::fs::write(d.join("forge-1.7.10-10.13.4.1614-1.7.10-universal.jar"), b"x").unwrap();
        std::fs::write(d.join("forge-1.7.10-10.13.4.1614-1.7.10-installer.jar"), b"x").unwrap();
        assert_eq!(detect_launch(&d).unwrap()[1], "forge-1.7.10-10.13.4.1614-1.7.10-universal.jar");
        std::fs::write(d.join("quilt-server-launch.jar"), b"x").unwrap();
        assert_eq!(detect_launch(&d).unwrap()[1], "quilt-server-launch.jar");
        std::fs::write(d.join("fabric-server-launch.jar"), b"x").unwrap();
        assert_eq!(detect_launch(&d).unwrap()[1], "fabric-server-launch.jar");
        let args = d.join("libraries/net/minecraftforge/forge/1.20.1-47.3.0");
        std::fs::create_dir_all(&args).unwrap();
        let name = if cfg!(windows) { "win_args.txt" } else { "unix_args.txt" };
        std::fs::write(args.join(name), b"x").unwrap();
        let a = detect_launch(&d).unwrap();
        assert_eq!(a.last().unwrap(), "nogui");
        assert!(a[0].starts_with("@libraries/net/minecraftforge/forge/1.20.1-47.3.0/"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
