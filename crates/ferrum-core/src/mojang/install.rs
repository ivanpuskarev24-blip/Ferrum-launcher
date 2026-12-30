use super::manifest::VersionManifest;
use super::version::*;
use crate::http::{self, DownloadJob};
use crate::paths::Paths;
use crate::progress::SharedProgress;
use crate::util::maven_path;
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Полностью подготовленная к запуску версия (всё скачано, пути известны).
#[derive(Debug, Clone)]
pub struct ResolvedVersion {
    pub id: String,
    pub base_id: String,
    pub json: VersionJson,
    pub client_jar: PathBuf,
    pub classpath: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub assets_index_id: String,
    pub virtual_assets_dir: Option<PathBuf>,
    pub log_config: Option<(PathBuf, String)>,
    pub required_java: u32,
}

#[derive(Debug, Deserialize)]
struct AssetObject {
    hash: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct AssetIndex {
    objects: HashMap<String, AssetObject>,
    #[serde(default, rename = "virtual")]
    is_virtual: bool,
}

pub fn version_json_path(paths: &Paths, id: &str) -> PathBuf {
    paths.versions_dir().join(id).join(format!("{id}.json"))
}

pub fn read_version_json(paths: &Paths, id: &str) -> Result<VersionJson> {
    let p = version_json_path(paths, id);
    let s = std::fs::read_to_string(&p).with_context(|| crate::tf!("нет файла версии {}", p.display()))?;
    serde_json::from_str(&s).with_context(|| crate::tf!("не удалось разобрать {}", p.display()))
}

async fn ensure_version_json(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    id: &str,
) -> Result<VersionJson> {
    let p = version_json_path(paths, id);
    if !p.exists() {
        let entry = manifest.and_then(|m| m.find(id)).ok_or_else(|| {
            anyhow!("{}", crate::tf!("версия {} не установлена, а в манифесте Mojang её нет (нужен интернет)", id))
        })?;
        http::download_file(c, &entry.url, &p, entry.sha1.as_deref(), None).await?;
    }
    read_version_json(paths, id)
}

/// Склеивает цепочку inheritsFrom. Возвращает (итоговый JSON, id корневой ванильной версии).
pub async fn resolve(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    id: &str,
) -> Result<(VersionJson, String)> {
    let mut chain: Vec<VersionJson> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    let mut cur = id.to_string();
    loop {
        if ids.len() > 6 {
            bail!("{}", crate::tf!("слишком глубокая цепочка inheritsFrom у {}", id));
        }
        let j = ensure_version_json(paths, c, manifest, &cur).await?;
        let parent = j.inherits_from.clone();
        ids.push(cur.clone());
        chain.push(j);
        match parent {
            Some(p) => cur = p,
            None => break,
        }
    }
    let base_id = ids.last().cloned().unwrap_or_else(|| id.to_string());
    let mut merged = chain.pop().ok_or_else(|| anyhow!("{}", crate::i18n::tr("пустая цепочка версий")))?;
    while let Some(child) = chain.pop() {
        merged = child.merge_parent(merged);
    }
    Ok((merged, base_id))
}

struct LibFile {
    rel: String,
    urls: Vec<String>,
    sha1: Option<String>,
    size: u64,
}

const FALLBACK_REPOS: [&str; 5] = [
    "https://libraries.minecraft.net/",
    "https://maven.minecraftforge.net/",
    "https://repo1.maven.org/maven2/",
    "https://maven.fabricmc.net/",
    "https://maven.neoforged.net/releases/",
];

fn normalize_base(u: &str) -> String {
    let mut s = match u.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => u.to_string(),
    };
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

fn maven_urls(lib: &Library, rel: &str) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(base) = &lib.url {
        urls.push(format!("{}{rel}", normalize_base(base)));
    }
    for r in FALLBACK_REPOS {
        let u = format!("{r}{rel}");
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    urls
}

fn lib_main_file(lib: &Library) -> Option<LibFile> {
    if let Some(a) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
        let rel = a.path.clone().or_else(|| maven_path(&lib.name))?;
        let mut urls = Vec::new();
        if !a.url.is_empty() {
            urls.push(a.url.clone());
        }
        for u in maven_urls(lib, &rel) {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
        return Some(LibFile { rel, urls, sha1: a.sha1.clone(), size: a.size.unwrap_or(0) });
    }
    if lib.natives.is_some() {
        return None; // старый формат: есть только classifiers
    }
    let rel = maven_path(&lib.name)?;
    let urls = maven_urls(lib, &rel);
    Some(LibFile { rel, urls, sha1: None, size: 0 })
}

fn lib_native_file(lib: &Library, env: &RuleEnv) -> Option<LibFile> {
    let map = lib.natives.as_ref()?;
    let arch_bits = if cfg!(target_pointer_width = "64") { "64" } else { "32" };
    let classifier = map.get(env.os_name)?.replace("${arch}", arch_bits);
    let art = lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()).and_then(|c| c.get(&classifier));
    let Some(art) = art else {
        // Старый формат (Forge 1.7.10 и т.п.): блока downloads нет, файл определяется по координатам Maven + классификатору.
        let rel = maven_path(&format!("{}:{classifier}", lib.name))?;
        let urls = maven_urls(lib, &rel);
        return Some(LibFile { rel, urls, sha1: None, size: 0 });
    };
    let rel = art
        .path
        .clone()
        .or_else(|| maven_path(&format!("{}:{classifier}", lib.name)))?;
    let mut urls = Vec::new();
    if !art.url.is_empty() {
        urls.push(art.url.clone());
    }
    for u in maven_urls(lib, &rel) {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    Some(LibFile { rel, urls, sha1: art.sha1.clone(), size: art.size.unwrap_or(0) })
}

fn extract_natives(jars: &[(PathBuf, Vec<String>)], dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for (jar, exclude) in jars {
        let f = std::fs::File::open(jar).with_context(|| crate::tf!("открытие {}", jar.display()))?;
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f))?;
        for i in 0..zip.len() {
            let mut e = zip.by_index(i)?;
            let name = e.name().map(|n| n.to_string()).unwrap_or_default();
            if e.is_dir() || exclude.iter().any(|x| name.starts_with(x.as_str())) {
                continue;
            }
            let rel: PathBuf = match e.enclosed_name() {
                Some(p) => p.to_path_buf(),
                None => continue,
            };
            let out = dest.join(rel);
            if let Ok(meta) = std::fs::metadata(&out) {
                if meta.len() == e.size() {
                    continue; // уже распаковано (файл может быть занят запущенной игрой)
                }
            }
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut o = std::fs::File::create(&out)?;
            std::io::copy(&mut e, &mut o)?;
        }
    }
    Ok(())
}

/// Проверяет кэш-зависимость перед запуском. Размер ловит обрезанные загрузки,
/// а JAR загрузчиков дополнительно проверяется как архив и по SHA-1, если он указан.
fn cached_dependency_valid(path: &Path, size: u64, sha1: Option<&str>, loader_artifact: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if !meta.is_file() || (size > 0 && meta.len() != size) {
        return false;
    }
    if loader_artifact && !crate::loaders::forge::is_valid_jar(path) {
        return false;
    }
    if loader_artifact {
        if let Some(expected) = sha1 {
            return http::file_sha1(path).is_ok_and(|got| got.eq_ignore_ascii_case(expected));
        }
    }
    true
}

fn is_loader_artifact(name: &str) -> bool {
    let coordinate = name.split('@').next().unwrap_or(name);
    [
        "net.minecraftforge:forge:",
        "net.neoforged:forge:",
        "net.neoforged:neoforge:",
        "net.fabricmc:fabric-loader:",
        "org.quiltmc:quilt-loader:",
    ]
    .iter()
    .any(|prefix| coordinate.starts_with(prefix))
}

/// Скачивает всё необходимое для версии (клиент, библиотеки, natives, ассеты, лог-конфиг).
/// Работает и офлайн, если всё уже на диске.
pub async fn prepare(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    id: &str,
    concurrency: usize,
    progress: &SharedProgress,
) -> Result<ResolvedVersion> {
    progress.set_label(&crate::tf!("Minecraft {}: чтение описания версии", id));
    let (json, base_id) = resolve(paths, c, manifest, id).await?;
    let env = RuleEnv::current(HashMap::new());

    let mut jobs: Vec<DownloadJob> = Vec::new();
    let mut classpath: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut natives: Vec<(PathBuf, Vec<String>)> = Vec::new();

    for lib in &json.libraries {
        if !rules_allow(&lib.rules, &env) {
            continue;
        }
        if let Some(f) = lib_main_file(lib) {
            let dest = paths.libraries_dir().join(&f.rel);
            if seen.insert(dest.clone()) {
                classpath.push(dest.clone());
                let loader_artifact = is_loader_artifact(&lib.name);
                if !cached_dependency_valid(&dest, f.size, f.sha1.as_deref(), loader_artifact) {
                    if dest.exists() {
                        std::fs::remove_file(&dest)
                            .with_context(|| crate::tf!("не удалось удалить повреждённую библиотеку {}", dest.display()))?;
                    }
                    jobs.push(DownloadJob { urls: f.urls, dest, sha1: f.sha1, size: f.size, curseforge_key: None });
                }
            }
        }
        if let Some(f) = lib_native_file(lib, &env) {
            let dest = paths.libraries_dir().join(&f.rel);
            let exclude = lib.extract.as_ref().map(|e| e.exclude.clone()).unwrap_or_default();
            natives.push((dest.clone(), exclude));
            if !cached_dependency_valid(&dest, f.size, f.sha1.as_deref(), false) && seen.insert(dest.clone()) {
                if dest.exists() {
                    std::fs::remove_file(&dest)
                        .with_context(|| crate::tf!("не удалось удалить повреждённую native-библиотеку {}", dest.display()))?;
                }
                jobs.push(DownloadJob { urls: f.urls, dest, sha1: f.sha1, size: f.size, curseforge_key: None });
            }
        }
    }

    let client_jar = paths.versions_dir().join(&base_id).join(format!("{base_id}.jar"));
    if !client_jar.exists() {
        let d = json
            .downloads
            .as_ref()
            .and_then(|d| d.client.as_ref())
            .ok_or_else(|| anyhow!("{}", crate::tf!("у версии {} нет ссылки на клиентский jar", id)))?;
        jobs.push(DownloadJob {
            urls: vec![d.url.clone()],
            dest: client_jar.clone(),
            sha1: d.sha1.clone(),
            size: d.size.unwrap_or(0),
            curseforge_key: None,
        });
    }
    // Forge/NeoForge 1.17+ стартуют через BootstrapLauncher: он превращает каждый jar из -cp в модуль, и ванильный
    // клиент (`1.20.1.jar`) конфликтует с модулем minecraft из libraries («Module minecraft contains package …»).
    // Официальный лаунчер прячет его по имени из -DignoreList, мы просто не кладём его в classpath.
    let bootstrap = json.main_class.as_deref().map(|m| m.contains("bootstraplauncher")).unwrap_or(false);
    if !bootstrap {
        classpath.push(client_jar.clone());
    }

    // Ассеты
    let ai = json.asset_index.clone().ok_or_else(|| anyhow!("{}", crate::tf!("у версии {} нет assetIndex", id)))?;
    let index_path = paths.assets_dir().join("indexes").join(format!("{}.json", ai.id));
    http::download_file(c, &ai.url, &index_path, ai.sha1.as_deref(), None).await?;
    let index: AssetIndex = serde_json::from_str(&std::fs::read_to_string(&index_path)?)
        .context(crate::i18n::tr("разбор индекса ассетов"))?;
    let mut seen_hash: HashSet<&str> = HashSet::new();
    for obj in index.objects.values() {
        if obj.hash.len() < 3 || !seen_hash.insert(obj.hash.as_str()) {
            continue;
        }
        let sub = &obj.hash[..2];
        let dest = paths.assets_dir().join("objects").join(sub).join(&obj.hash);
        if !dest.exists() {
            jobs.push(DownloadJob {
                urls: vec![format!("https://resources.download.minecraft.net/{sub}/{}", obj.hash)],
                dest,
                sha1: Some(obj.hash.clone()),
                size: obj.size,
                curseforge_key: None,
            });
        }
    }

    // Конфиг логирования (закрывает Log4Shell в старых версиях)
    let mut log_config = None;
    if let Some(lc) = json.logging.as_ref().and_then(|l| l.client.as_ref()) {
        let dest = paths.assets_dir().join("log_configs").join(&lc.file.id);
        if !dest.exists() {
            jobs.push(DownloadJob {
                urls: vec![lc.file.url.clone()],
                dest: dest.clone(),
                sha1: lc.file.sha1.clone(),
                size: lc.file.size.unwrap_or(0),
                curseforge_key: None,
            });
        }
        log_config = Some((dest, lc.argument.clone()));
    }

    if !jobs.is_empty() {
        progress.set_label(&crate::tf!("Скачивание Minecraft {}: библиотеки, клиент, ресурсы", id));
        http::download_all(c, jobs, concurrency, progress).await?;
    }

    let natives_dir = paths.versions_dir().join(id).join("natives");
    if !natives.is_empty() {
        let nd = natives_dir.clone();
        tokio::task::spawn_blocking(move || extract_natives(&natives, &nd)).await??;
    }

    // Старые версии (assets "virtual"): копия ассетов под читаемыми именами
    let mut virtual_assets_dir = None;
    if index.is_virtual {
        let vdir = paths.assets_dir().join("virtual").join(&ai.id);
        let objects_dir = paths.assets_dir().join("objects");
        let pairs: Vec<(String, String)> = index
            .objects
            .iter()
            .map(|(n, o)| (n.clone(), o.hash.clone()))
            .collect();
        let vd = vdir.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            for (name, hash) in pairs {
                let dest = vd.join(&name);
                if dest.exists() || hash.len() < 3 {
                    continue;
                }
                if let Some(p) = dest.parent() {
                    std::fs::create_dir_all(p)?;
                }
                std::fs::copy(objects_dir.join(&hash[..2]).join(&hash), &dest)?;
            }
            Ok(())
        })
        .await??;
        virtual_assets_dir = Some(vdir);
    }

    let required_java = json.required_java();
    Ok(ResolvedVersion {
        id: id.to_string(),
        base_id,
        json,
        client_jar,
        classpath,
        natives_dir,
        assets_index_id: ai.id,
        virtual_assets_dir,
        log_config,
        required_java,
    })
}

/// Только JSON + клиентский jar ванили (нужно установщикам Forge/NeoForge).
pub async fn ensure_vanilla_jar(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    mc: &str,
) -> Result<VersionJson> {
    let json = ensure_version_json(paths, c, manifest, mc).await?;
    let jar = paths.versions_dir().join(mc).join(format!("{mc}.jar"));
    if !jar.exists() {
        let d = json
            .downloads
            .as_ref()
            .and_then(|d| d.client.as_ref())
            .ok_or_else(|| anyhow!("{}", crate::tf!("у версии {} нет клиентского jar", mc)))?;
        http::download_file(c, &d.url, &jar, d.sha1.as_deref(), None).await?;
    }
    Ok(json)
}

#[cfg(test)]
mod legacy_natives_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn cached_loader_library_requires_valid_archive_and_checksum() {
        let dir = std::env::temp_dir().join(format!("ferrum-loader-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("loader.jar");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&jar).unwrap());
        archive.start_file("META-INF/MANIFEST.MF", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"Manifest-Version: 1.0\n").unwrap();
        archive.finish().unwrap();
        let size = std::fs::metadata(&jar).unwrap().len();
        let sha1 = http::file_sha1(&jar).unwrap();
        assert!(cached_dependency_valid(&jar, size, Some(sha1.as_str()), true));
        assert!(!cached_dependency_valid(&jar, size + 1, Some(&sha1), true));
        assert!(!cached_dependency_valid(&jar, size, Some("0000000000000000000000000000000000000000"), true));

        std::fs::write(&jar, b"not a jar").unwrap();
        assert!(!cached_dependency_valid(&jar, 0, None, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loader_artifact_detection_covers_all_supported_loaders() {
        assert!(is_loader_artifact("net.minecraftforge:forge:1.20.1-47.4.0"));
        assert!(is_loader_artifact("net.neoforged:forge:1.20.1-47.1.106"));
        assert!(is_loader_artifact("net.neoforged:neoforge:21.1.172"));
        assert!(is_loader_artifact("net.fabricmc:fabric-loader:0.16.0"));
        assert!(is_loader_artifact("org.quiltmc:quilt-loader:0.26.0"));
        assert!(!is_loader_artifact("com.mojang:logging:1.5.0"));
    }

    #[test]
    fn old_format_native_without_downloads_is_found() {
        let lib: Library = serde_json::from_str(
            r#"{"name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.1","natives":{"windows":"natives-windows","linux":"natives-linux"},"extract":{"exclude":["META-INF/"]}}"#,
        )
        .unwrap();
        let env = RuleEnv::current(HashMap::new());
        let f = lib_native_file(&lib, &env);
        if cfg!(windows) || cfg!(target_os = "linux") {
            let f = f.expect("native file");
            assert!(f.rel.ends_with("lwjgl-platform-2.9.1-natives-windows.jar") || f.rel.ends_with("lwjgl-platform-2.9.1-natives-linux.jar"), "{}", f.rel);
            assert!(!f.urls.is_empty());
        }
    }
}
