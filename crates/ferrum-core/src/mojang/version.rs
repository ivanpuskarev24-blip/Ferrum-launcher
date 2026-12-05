use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Clone)]
pub struct RuleEnv {
    pub os_name: &'static str,
    pub arch: &'static str,
    pub os_version: String,
    pub features: HashMap<String, bool>,
}

impl RuleEnv {
    pub fn current(features: HashMap<String, bool>) -> Self {
        let os_name = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "osx"
        } else {
            "linux"
        };
        let arch = match std::env::consts::ARCH {
            "x86" => "x86",
            "aarch64" => "arm64",
            _ => "x86_64",
        };
        let os_version = if cfg!(windows) { "10.0".to_string() } else { String::new() };
        RuleEnv { os_name, arch, os_version, features }
    }
}

impl Rule {
    fn matches(&self, env: &RuleEnv) -> bool {
        if let Some(os) = &self.os {
            if let Some(n) = &os.name {
                if n != env.os_name {
                    return false;
                }
            }
            if let Some(a) = &os.arch {
                if a != env.arch {
                    return false;
                }
            }
            if let Some(v) = &os.version {
                match regex::Regex::new(v) {
                    Ok(re) => {
                        if !re.is_match(&env.os_version) {
                            return false;
                        }
                    }
                    Err(_) => return false,
                }
            }
        }
        if let Some(f) = &self.features {
            for (k, want) in f {
                if env.features.get(k).copied().unwrap_or(false) != *want {
                    return false;
                }
            }
        }
        true
    }
}

/// Семантика Mojang: правил нет — разрешено; иначе последнее подошедшее правило решает.
pub fn rules_allow(rules: &[Rule], env: &RuleEnv) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for r in rules {
        if r.matches(env) {
            allowed = r.action == "allow";
        }
    }
    allowed
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ArgValue {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Argument {
    Plain(String),
    Ruled {
        #[serde(default)]
        rules: Vec<Rule>,
        value: ArgValue,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Argument>,
    #[serde(default)]
    pub jvm: Vec<Argument>,
}

pub fn resolve_args(args: &[Argument], env: &RuleEnv) -> Vec<String> {
    let mut out = Vec::new();
    for a in args {
        match a {
            Argument::Plain(s) => out.push(s.clone()),
            Argument::Ruled { rules, value } => {
                if rules_allow(rules, env) {
                    match value {
                        ArgValue::One(s) => out.push(s.clone()),
                        ArgValue::Many(v) => out.extend(v.iter().cloned()),
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Artifact {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct LibDownloads {
    #[serde(default)]
    pub artifact: Option<Artifact>,
    #[serde(default)]
    pub classifiers: Option<HashMap<String, Artifact>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ExtractRule {
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Library {
    pub name: String,
    #[serde(default)]
    pub downloads: Option<LibDownloads>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
    #[serde(default)]
    pub extract: Option<ExtractRule>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DownloadRef {
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Downloads {
    #[serde(default)]
    pub client: Option<DownloadRef>,
    #[serde(default)]
    pub server: Option<DownloadRef>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndexRef {
    pub id: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    pub url: String,
    #[serde(default)]
    pub total_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    #[serde(default)]
    pub component: String,
    pub major_version: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LoggingFile {
    pub id: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LoggingClient {
    pub argument: String,
    pub file: LoggingFile,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct LoggingInfo {
    #[serde(default)]
    pub client: Option<LoggingClient>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    pub id: String,
    #[serde(default)]
    pub inherits_from: Option<String>,
    #[serde(default)]
    pub jar: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub main_class: Option<String>,
    #[serde(default)]
    pub minecraft_arguments: Option<String>,
    #[serde(default)]
    pub arguments: Option<Arguments>,
    #[serde(default)]
    pub asset_index: Option<AssetIndexRef>,
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(default)]
    pub downloads: Option<Downloads>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(default)]
    pub java_version: Option<JavaVersion>,
    #[serde(default)]
    pub logging: Option<LoggingInfo>,
}

fn lib_key(l: &Library) -> String {
    let p: Vec<&str> = l.name.split(':').collect();
    if p.len() >= 4 {
        format!("{}:{}:{}", p[0], p[1], p[3])
    } else if p.len() >= 2 {
        format!("{}:{}", p[0], p[1])
    } else {
        l.name.clone()
    }
}

impl VersionJson {
    /// Версия-наследник (Fabric/Forge) поверх родителя (ваниль). Библиотеки наследника идут первыми.
    pub fn merge_parent(self, parent: VersionJson) -> VersionJson {
        let child_keys: HashSet<String> = self.libraries.iter().map(lib_key).collect();
        let mut libs = self.libraries;
        for l in parent.libraries {
            if !child_keys.contains(&lib_key(&l)) {
                libs.push(l);
            }
        }
        let arguments = match (self.arguments, parent.arguments) {
            (Some(c), Some(p)) => {
                let mut game = p.game;
                game.extend(c.game);
                let mut jvm = p.jvm;
                jvm.extend(c.jvm);
                Some(Arguments { game, jvm })
            }
            (Some(c), None) => Some(c),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        };
        VersionJson {
            id: self.id,
            inherits_from: None,
            jar: self.jar.or(parent.jar),
            kind: self.kind.or(parent.kind),
            main_class: self.main_class.or(parent.main_class),
            minecraft_arguments: self.minecraft_arguments.or(parent.minecraft_arguments),
            arguments,
            asset_index: self.asset_index.or(parent.asset_index),
            assets: self.assets.or(parent.assets),
            downloads: self.downloads.or(parent.downloads),
            libraries: libs,
            java_version: self.java_version.or(parent.java_version),
            logging: self.logging.or(parent.logging),
        }
    }

    /// Нужная версия Java (у старых версий поле отсутствует — это Java 8).
    pub fn required_java(&self) -> u32 {
        self.java_version.as_ref().map(|j| j.major_version).unwrap_or(8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VANILLA: &str = r#"{
      "id":"1.20.1","type":"release","mainClass":"net.minecraft.client.main.Main",
      "assets":"5","assetIndex":{"id":"5","sha1":"x","size":1,"url":"http://x","totalSize":2},
      "javaVersion":{"component":"java-runtime-gamma","majorVersion":17},
      "arguments":{"game":["--username","${auth_player_name}",
          {"rules":[{"action":"allow","features":{"has_custom_resolution":true}}],"value":["--width","${resolution_width}"]}],
        "jvm":[{"rules":[{"action":"allow","os":{"name":"windows"}}],"value":"-XX:HeapDumpPath=x"},"-cp","${classpath}"]},
      "libraries":[
        {"name":"com.mojang:logging:1.1.1","downloads":{"artifact":{"path":"com/mojang/logging/1.1.1/logging-1.1.1.jar","sha1":"a","size":1,"url":"https://libraries.minecraft.net/l.jar"}}},
        {"name":"org.lwjgl:lwjgl:3.3.1:natives-windows","rules":[{"action":"allow","os":{"name":"windows"}}],
         "downloads":{"artifact":{"path":"org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1-natives-windows.jar","sha1":"b","size":2,"url":"https://libraries.minecraft.net/x.jar"}}}],
      "downloads":{"client":{"sha1":"c","size":3,"url":"https://piston-data.mojang.com/client.jar"}}
    }"#;

    const FABRIC: &str = r#"{"id":"fabric-loader-0.15.11-1.20.1","inheritsFrom":"1.20.1","type":"release",
      "mainClass":"net.fabricmc.loader.impl.launch.knot.KnotClient",
      "arguments":{"game":[],"jvm":["-DFabricMcEmu= net.minecraft.client.main.Main "]},
      "libraries":[{"name":"net.fabricmc:fabric-loader:0.15.11","url":"https://maven.fabricmc.net/"},
                   {"name":"com.mojang:logging:9.9.9"}]}"#;

    fn env(os: &'static str, custom_res: bool) -> RuleEnv {
        let mut f = HashMap::new();
        f.insert("has_custom_resolution".to_string(), custom_res);
        RuleEnv { os_name: os, arch: "x86_64", os_version: "10.0".into(), features: f }
    }

    #[test]
    fn rules_and_args() {
        let v: VersionJson = serde_json::from_str(VANILLA).unwrap();
        let a = v.arguments.unwrap();
        let win = resolve_args(&a.jvm, &env("windows", false));
        assert_eq!(win, vec!["-XX:HeapDumpPath=x", "-cp", "${classpath}"]);
        let lin = resolve_args(&a.jvm, &env("linux", false));
        assert_eq!(lin, vec!["-cp", "${classpath}"]);
        assert_eq!(resolve_args(&a.game, &env("windows", false)).len(), 2);
        assert_eq!(resolve_args(&a.game, &env("windows", true)).len(), 4);
        assert_eq!(v.libraries.len(), 2);
        assert!(rules_allow(&v.libraries[1].rules, &env("windows", false)));
        assert!(!rules_allow(&v.libraries[1].rules, &env("linux", false)));
    }

    #[test]
    fn merge_child_over_parent() {
        let p: VersionJson = serde_json::from_str(VANILLA).unwrap();
        let c: VersionJson = serde_json::from_str(FABRIC).unwrap();
        let m = c.merge_parent(p);
        assert_eq!(m.id, "fabric-loader-0.15.11-1.20.1");
        assert_eq!(m.main_class.as_deref(), Some("net.fabricmc.loader.impl.launch.knot.KnotClient"));
        assert_eq!(m.required_java(), 17);
        // fabric-loader + свой logging (приоритет у наследника) + natives из родителя
        assert_eq!(m.libraries.len(), 3);
        assert_eq!(m.libraries[1].name, "com.mojang:logging:9.9.9");
        assert_eq!(m.arguments.as_ref().unwrap().jvm.len(), 4);
        assert!(m.downloads.is_some());
    }
}
