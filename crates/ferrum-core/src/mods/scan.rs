use super::Side;
use crate::loaders::Loader;
use crate::util::bytes_contains;
use anyhow::Result;
use std::collections::BTreeSet;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use crate::tf;

/// Сведения о моде, прочитанные из jar.
#[derive(Clone, Debug)]
pub struct ModInfo {
    pub file_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub loaders: Vec<Loader>,
    pub mod_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    /// Сторона, объявленная самим модом (Unknown — мод не сказал).
    pub meta_side: Side,
    pub side_reason: String,
    /// Старый Forge: в классе мода найден `clientSideOnly`.
    pub legacy_client_only: bool,
    /// Версии Minecraft, упомянутые в метаданных мода (до 4 штук).
    pub mc_hints: Vec<String>,
    pub depends: Vec<String>,
    /// Префиксы пакетов (`com/foo/bar`) — чтобы находить мод по стеку из лога.
    pub packages: Vec<String>,
    pub size: u64,
}

impl ModInfo {
    pub fn empty(path: &Path) -> ModInfo {
        let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        ModInfo {
            enabled: !file_name.ends_with(".disabled"),
            file_name,
            path: path.to_path_buf(),
            loaders: vec![],
            mod_id: None,
            name: None,
            version: None,
            meta_side: Side::Unknown,
            side_reason: String::new(),
            legacy_client_only: false,
            mc_hints: vec![],
            depends: vec![],
            packages: vec![],
            size: 0,
        }
    }

    pub fn display_name(&self) -> String {
        self.name.clone().or_else(|| self.mod_id.clone()).unwrap_or_else(|| self.file_name.clone())
    }

    pub fn supports(&self, loader: Loader) -> bool {
        self.loaders.is_empty() || self.loaders.contains(&loader)
    }
}

fn read_text<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    let mut f = zip.by_name(name).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).trim_start_matches('\u{feff}').to_string())
}

fn set_side(info: &mut ModInfo, side: Side, reason: &str) {
    if info.meta_side == Side::Unknown {
        info.meta_side = side;
        info.side_reason = reason.to_string();
    }
}

/// Все версии вида `1.20.1` / `1.21` в строке (`[1.20.1,1.21)`, `~1.20`, `>=1.19 <1.20`).
pub fn mc_tokens(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r"\d+(?:\.\d+)+").unwrap();
    let mut out: Vec<String> = Vec::new();
    for m in re.find_iter(text) {
        let t = m.as_str();
        let parts: Vec<&str> = t.split('.').collect();
        let ok = parts[0] == "1" && (2..=3).contains(&parts.len()) && parts[1..].iter().all(|p| p.len() <= 2);
        if ok && !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out.truncate(4);
    out
}

fn add_hints(info: &mut ModInfo, text: &str) {
    for t in mc_tokens(text) {
        if !info.mc_hints.contains(&t) && info.mc_hints.len() < 4 {
            info.mc_hints.push(t);
        }
    }
}

fn s(v: &serde_json::Value) -> Option<String> {
    v.as_str().map(|x| x.to_string())
}

fn parse_fabric(t: &str, info: &mut ModInfo) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(t) else { return };
    info.loaders.push(Loader::Fabric);
    info.mod_id = info.mod_id.take().or_else(|| s(&v["id"]));
    info.name = info.name.take().or_else(|| s(&v["name"]));
    info.version = info.version.take().or_else(|| s(&v["version"]));
    if let Some(d) = v["depends"].as_object() {
        info.depends.extend(d.keys().cloned());
        match &d.get("minecraft") {
            Some(serde_json::Value::String(t)) => add_hints(info, t),
            Some(serde_json::Value::Array(a)) => {
                for x in a {
                    if let Some(t) = x.as_str() {
                        add_hints(info, t);
                    }
                }
            }
            _ => {}
        }
    }
    match v["environment"].as_str() {
        Some("client") => set_side(info, Side::Client, "fabric.mod.json: environment=client"),
        Some("server") => set_side(info, Side::Server, "fabric.mod.json: environment=server"),
        _ => set_side(info, Side::Both, "fabric.mod.json: environment=*"),
    }
}

fn parse_quilt(t: &str, info: &mut ModInfo) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(t) else { return };
    let q = &v["quilt_loader"];
    info.loaders.push(Loader::Quilt);
    info.mod_id = info.mod_id.take().or_else(|| s(&q["id"]));
    info.version = info.version.take().or_else(|| s(&q["version"]));
    info.name = info.name.take().or_else(|| s(&q["metadata"]["name"]));
    if let Some(arr) = q["depends"].as_array() {
        for d in arr {
            if let Some(id) = d.as_str().map(|x| x.to_string()).or_else(|| s(&d["id"])) {
                info.depends.push(id);
            }
        }
    }
    match v["minecraft"]["environment"].as_str() {
        Some("client") => set_side(info, Side::Client, "quilt.mod.json: environment=client"),
        Some("dedicated_server") => set_side(info, Side::Server, "quilt.mod.json: environment=dedicated_server"),
        _ => set_side(info, Side::Both, "quilt.mod.json: environment=*"),
    }
}

fn parse_mods_toml(t: &str, info: &mut ModInfo, loader: Loader) {
    let Ok(v) = toml::from_str::<toml::Table>(t) else {
        info.loaders.push(loader);
        return;
    };
    info.loaders.push(loader);
    if let Some(m0) = v.get("mods").and_then(|m| m.as_array()).and_then(|a| a.first()) {
        let g = |k: &str| m0.get(k).and_then(|x| x.as_str()).map(|x| x.to_string());
        info.mod_id = info.mod_id.take().or_else(|| g("modId"));
        info.name = info.name.take().or_else(|| g("displayName"));
        info.version = info.version.take().or_else(|| g("version"));
    }
    let mut sides: Vec<String> = Vec::new();
    if let Some(deps) = v.get("dependencies").and_then(|d| d.as_table()) {
        for arr in deps.values() {
            let Some(arr) = arr.as_array() else { continue };
            for d in arr {
                let id = d.get("modId").and_then(|x| x.as_str()).unwrap_or("");
                if id == "minecraft" {
                    if let Some(r) = d.get("versionRange").and_then(|x| x.as_str()) {
                        add_hints(info, r);
                    }
                }
                if id == "minecraft" || id == "forge" || id == "neoforge" {
                    let side = d.get("side").and_then(|x| x.as_str()).unwrap_or("BOTH").to_uppercase();
                    sides.push(side);
                } else if !id.is_empty() {
                    let mandatory = d.get("mandatory").and_then(|x| x.as_bool()).unwrap_or(true);
                    let dtype = d.get("type").and_then(|x| x.as_str()).unwrap_or("required");
                    if mandatory && dtype != "optional" {
                        info.depends.push(id.to_string());
                    }
                }
            }
        }
    }
    let file = if loader == Loader::NeoForge { "neoforge.mods.toml" } else { "mods.toml" };
    if !sides.is_empty() && sides.iter().all(|x| x == "CLIENT") {
        set_side(info, Side::Client, &tf!("{}: зависимости с side=CLIENT", file));
    } else if !sides.is_empty() && sides.iter().all(|x| x == "SERVER") {
        set_side(info, Side::Server, &tf!("{}: зависимости с side=SERVER", file));
    } else {
        set_side(info, Side::Both, &format!("{file}: side=BOTH"));
    }
}

fn parse_mcmod_info(t: &str, info: &mut ModInfo) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(t) else { return };
    let first = if v.is_array() { v.get(0).cloned() } else { v["modList"].get(0).cloned() };
    info.loaders.push(Loader::Forge);
    if let Some(m) = first {
        info.mod_id = info.mod_id.take().or_else(|| s(&m["modid"]));
        info.name = info.name.take().or_else(|| s(&m["name"]));
        info.version = info.version.take().or_else(|| s(&m["version"]));
        if let Some(t) = m["mcversion"].as_str() {
            add_hints(info, t);
        }
        if let Some(arr) = m["requiredMods"].as_array().or_else(|| m["dependencies"].as_array()) {
            info.depends.extend(arr.iter().filter_map(|x| x.as_str().map(|y| y.to_string())));
        }
    }
}

/// Только для старого Forge: ищем в классах `@Mod(clientSideOnly = true)`.
fn legacy_client_only<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, class_names: &[String]) -> bool {
    for name in class_names.iter().take(3000) {
        let Ok(mut f) = zip.by_name(name) else { continue };
        if f.size() > 200_000 {
            continue;
        }
        let mut buf = Vec::with_capacity(f.size() as usize);
        if f.read_to_end(&mut buf).is_err() {
            continue;
        }
        let is_mod = bytes_contains(&buf, b"Lcpw/mods/fml/common/Mod;")
            || bytes_contains(&buf, b"Lnet/minecraftforge/fml/common/Mod;");
        if is_mod && bytes_contains(&buf, b"clientSideOnly") {
            return true;
        }
    }
    false
}

pub fn scan_archive<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, info: &mut ModInfo) {
    if let Some(t) = read_text(zip, "fabric.mod.json") {
        parse_fabric(&t, info);
    }
    if let Some(t) = read_text(zip, "quilt.mod.json") {
        parse_quilt(&t, info);
    }
    if let Some(t) = read_text(zip, "META-INF/neoforge.mods.toml") {
        parse_mods_toml(&t, info, Loader::NeoForge);
    }
    if let Some(t) = read_text(zip, "META-INF/mods.toml") {
        parse_mods_toml(&t, info, Loader::Forge);
    }
    let mut legacy = false;
    if info.loaders.is_empty() {
        if let Some(t) = read_text(zip, "mcmod.info") {
            parse_mcmod_info(&t, info);
            legacy = true;
        }
    }

    let names: Vec<String> = zip.file_names().filter_map(|n| n.ok().map(|c| c.to_string())).collect();
    let classes: Vec<String> = names.into_iter().filter(|n| n.ends_with(".class")).collect();
    let mut pk: BTreeSet<String> = BTreeSet::new();
    for c in &classes {
        let dirs: Vec<&str> = c.split('/').collect();
        if dirs.len() > 2 {
            let n = (dirs.len() - 1).min(3);
            pk.insert(dirs[..n].join("/"));
        }
    }
    info.packages = pk.into_iter().take(60).collect();

    if legacy && legacy_client_only(zip, &classes) {
        info.legacy_client_only = true;
    }
}

pub fn scan_file(path: &Path) -> Result<ModInfo> {
    let mut info = ModInfo::empty(path);
    let f = std::fs::File::open(path)?;
    info.size = f.metadata()?.len();
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    scan_archive(&mut zip, &mut info);
    Ok(info)
}

/// Сканирует папку mods (включая отключённые `.jar.disabled`). Битые файлы остаются в списке без метаданных.
pub fn scan_dir(dir: &Path) -> Vec<ModInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !(name.ends_with(".jar") || name.ends_with(".jar.disabled")) {
            continue;
        }
        match scan_file(&p) {
            Ok(i) => out.push(i),
            Err(_) => out.push(ModInfo::empty(&p)),
        }
    }
    out.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
    out
}

#[derive(Clone, Debug)]
pub struct PluginInfo {
    pub file_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub name: Option<String>,
    pub version: Option<String>,
}

fn yaml_value(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    for line in text.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some(rest) = line.trim_end().strip_prefix(&prefix) {
            let v = rest.trim().trim_matches(|c| c == '\'' || c == '"').trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Плагины Bukkit/Spigot/Paper: имя и версия из `plugin.yml` / `paper-plugin.yml`.
pub fn scan_plugin_dir(dir: &Path) -> Vec<PluginInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let file_name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let low = file_name.to_lowercase();
        if !(low.ends_with(".jar") || low.ends_with(".jar.disabled")) {
            continue;
        }
        let mut info = PluginInfo { enabled: !low.ends_with(".disabled"), file_name, path: p.clone(), name: None, version: None };
        if let Ok(f) = std::fs::File::open(&p) {
            if let Ok(mut z) = zip::ZipArchive::new(std::io::BufReader::new(f)) {
                let text = read_text(&mut z, "paper-plugin.yml").or_else(|| read_text(&mut z, "plugin.yml"));
                if let Some(t) = text {
                    info.name = yaml_value(&t, "name");
                    info.version = yaml_value(&t, "version");
                }
            }
        }
        out.push(info);
    }
    out.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
    out
}

/// Включить/выключить мод (переименование `.jar` ⇄ `.jar.disabled`). Возвращает новое имя файла.
pub fn set_enabled(path: &Path, enabled: bool) -> Result<PathBuf> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let new_name = if enabled {
        name.strip_suffix(".disabled").unwrap_or(&name).to_string()
    } else if name.ends_with(".disabled") {
        name.clone()
    } else {
        format!("{name}.disabled")
    };
    let dest = path.with_file_name(&new_name);
    if dest != path {
        std::fs::rename(path, &dest)?;
    }
    Ok(dest)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    pub fn make_jar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            for (n, c) in files {
                z.start_file(*n, o).unwrap();
                z.write_all(c).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    fn scan_bytes(name: &str, data: Vec<u8>) -> ModInfo {
        let mut info = ModInfo::empty(Path::new(name));
        let mut z = zip::ZipArchive::new(Cursor::new(data)).unwrap();
        scan_archive(&mut z, &mut info);
        info
    }

    #[test]
    fn fabric_client_only() {
        let j = br#"{"id":"modmenu","name":"Mod Menu","version":"9.0","environment":"client","depends":{"fabricloader":">=0.15","minecraft":"1.20.x"}}"#;
        let i = scan_bytes("modmenu.jar", make_jar(&[("fabric.mod.json", j), ("com/terraformersmc/modmenu/Foo.class", b"x")]));
        assert_eq!(i.mod_id.as_deref(), Some("modmenu"));
        assert_eq!(i.meta_side, Side::Client);
        assert_eq!(i.loaders, vec![Loader::Fabric]);
        assert!(i.packages.contains(&"com/terraformersmc/modmenu".to_string()));
        assert!(i.depends.contains(&"fabricloader".to_string()));
    }

    #[test]
    fn forge_toml_sides() {
        let toml_client = br#"
modLoader="javafml"
loaderVersion="[47,)"
[[mods]]
modId="clientonly"
version="1.0"
displayName="Client Only"
[[dependencies.clientonly]]
modId="minecraft"
mandatory=true
versionRange="[1.20.1]"
side="CLIENT"
[[dependencies.clientonly]]
modId="forge"
mandatory=true
versionRange="[47,)"
side="CLIENT"
"#;
        let i = scan_bytes("c.jar", make_jar(&[("META-INF/mods.toml", toml_client)]));
        assert_eq!(i.meta_side, Side::Client);
        assert_eq!(i.mod_id.as_deref(), Some("clientonly"));

        let toml_both = br#"
[[mods]]
modId="both"
[[dependencies.both]]
modId="minecraft"
side="BOTH"
[[dependencies.both]]
modId="geckolib"
mandatory=true
side="BOTH"
"#;
        let i = scan_bytes("b.jar", make_jar(&[("META-INF/mods.toml", toml_both)]));
        assert_eq!(i.meta_side, Side::Both);
        assert_eq!(i.depends, vec!["geckolib"]);
    }

    #[test]
    fn legacy_annotation() {
        let class = b"....Lcpw/mods/fml/common/Mod;....clientSideOnly....";
        let i = scan_bytes(
            "old.jar",
            make_jar(&[("mcmod.info", br#"[{"modid":"oldmod","name":"Old","version":"1"}]"#), ("a/b/Main.class", class)]),
        );
        assert_eq!(i.mod_id.as_deref(), Some("oldmod"));
        assert!(i.legacy_client_only);
        assert_eq!(i.loaders, vec![Loader::Forge]);
    }

    #[test]
    fn mc_hints_from_metadata() {
        assert_eq!(mc_tokens("[1.20.1,1.21)"), vec!["1.20.1", "1.21"]);
        assert_eq!(mc_tokens("~1.20"), vec!["1.20"]);
        assert_eq!(mc_tokens(">=1.19 <1.20"), vec!["1.19", "1.20"]);
        assert!(mc_tokens("0.15.11").is_empty());
        let f = br#"{"id":"a","depends":{"minecraft":"~1.20.1"}}"#;
        assert_eq!(scan_bytes("a.jar", make_jar(&[("fabric.mod.json", f)])).mc_hints, vec!["1.20.1"]);
        let old = br#"[{"modid":"o","mcversion":"1.7.10"}]"#;
        assert_eq!(scan_bytes("o.jar", make_jar(&[("mcmod.info", old)])).mc_hints, vec!["1.7.10"]);
    }

    #[test]
    fn plugin_scan_reads_plugin_yml() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-plug-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let yml = b"name: EssentialsX\nversion: '2.20.1'\nmain: com.earth2me.essentials.Essentials\ncommands:\n  name: fake\n";
        std::fs::write(dir.join("essentials.jar"), make_jar(&[("plugin.yml", yml)])).unwrap();
        std::fs::write(dir.join("old.jar.disabled"), make_jar(&[("paper-plugin.yml", b"name: \"Old\"\nversion: 1.0\n")])).unwrap();
        std::fs::write(dir.join("readme.txt"), b"x").unwrap();
        let v = scan_plugin_dir(&dir);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].name.as_deref(), v[0].version.as_deref(), v[0].enabled), (Some("EssentialsX"), Some("2.20.1"), true));
        assert_eq!((v[1].name.as_deref(), v[1].enabled), (Some("Old"), false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enable_disable() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-en-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.jar");
        std::fs::write(&p, b"x").unwrap();
        let d = set_enabled(&p, false).unwrap();
        assert!(d.to_string_lossy().ends_with("x.jar.disabled") && d.exists());
        let e = set_enabled(&d, true).unwrap();
        assert!(e.ends_with("x.jar") && e.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Удаляет мод (файл, включённый или выключенный) и его запись в манифесте установленного.
pub fn remove_mod(dir: &Path, manifest_path: &Path, file_name: &str) -> anyhow::Result<()> {
    let base = file_name.trim_end_matches(".disabled");
    if base.is_empty() || base.contains(['/', '\\']) || base.contains("..") {
        anyhow::bail!("{}", crate::tf!("недопустимое имя файла: {}", file_name));
    }
    for name in [base.to_string(), format!("{base}.disabled")] {
        let p = dir.join(&name);
        if p.is_file() {
            std::fs::remove_file(&p)?;
        }
    }
    if manifest_path.exists() {
        let mut m = crate::mods::manifest::ModsManifest::load(manifest_path);
        let removed = m.mods.remove(base).is_some() | m.mods.remove(&format!("{base}.disabled")).is_some();
        if removed {
            m.save(manifest_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod remove_tests {
    use super::*;

    #[test]
    fn removes_file_disabled_copy_and_manifest_entry() {
        let dir = std::env::temp_dir().join(format!("ferrum-rm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jar.disabled"), b"x").unwrap();
        std::fs::write(dir.join("b.jar"), b"x").unwrap();
        let mf = dir.join("m.json");
        let mut m = crate::mods::manifest::ModsManifest::default();
        m.mods.insert("a.jar".into(), Default::default());
        m.mods.insert("b.jar".into(), Default::default());
        m.save(&mf).unwrap();
        remove_mod(&dir, &mf, "a.jar.disabled").unwrap();
        assert!(!dir.join("a.jar.disabled").exists() && dir.join("b.jar").exists());
        let m = crate::mods::manifest::ModsManifest::load(&mf);
        assert!(!m.mods.contains_key("a.jar") && m.mods.contains_key("b.jar"));
        assert!(remove_mod(&dir, &mf, "../x.jar").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
