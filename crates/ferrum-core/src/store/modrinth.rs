use super::*;
use crate::loaders::Loader;
use serde::Deserialize;
use std::collections::HashMap;

const BASE: &str = "https://api.modrinth.com/v2";

fn kind_str(k: ProjectKind) -> &'static str {
    match k {
        ProjectKind::Mod => "mod",
        ProjectKind::Modpack => "modpack",
        ProjectKind::ResourcePack => "resourcepack",
        ProjectKind::Shader => "shader",
        ProjectKind::Plugin => "mod",
    }
}

/// Facets Modrinth: массив массивов (внутри — ИЛИ, между — И).
pub fn build_facets(q: &SearchQuery) -> String {
    let mut f: Vec<Vec<String>> = Vec::new();
    if q.kind == ProjectKind::Plugin {
        // плагины — это проекты с платформами paper/spigot/bukkit…; тип проекта не фиксируем (в v2 он «mod»)
        if let Some(c) = q.plugin_core {
            f.push(c.plugin_loaders().iter().map(|l| format!("categories:{l}")).collect());
        }
    } else {
        f.push(vec![format!("project_type:{}", kind_str(q.kind))]);
    }
    if let Some(v) = &q.mc_version {
        f.push(vec![format!("versions:{v}")]);
    }
    if matches!(q.kind, ProjectKind::Mod | ProjectKind::Modpack) {
        if let Some(l) = q.loader.and_then(|l| l.modrinth_name()) {
            f.push(vec![format!("categories:{l}")]);
        }
    }
    if q.server_only && q.kind == ProjectKind::Mod {
        f.push(vec!["server_side:required".into(), "server_side:optional".into()]);
    }
    serde_json::to_string(&f).unwrap_or_else(|_| "[]".into())
}

fn loader_names(loader: Loader) -> Vec<&'static str> {
    match loader {
        Loader::Quilt => vec!["quilt", "fabric"], // Quilt запускает Fabric-моды
        l => l.modrinth_name().into_iter().collect(),
    }
}

#[derive(Deserialize)]
struct SearchResp {
    hits: Vec<Hit>,
    #[serde(default)]
    total_hits: u64,
}

#[derive(Deserialize)]
struct Hit {
    project_id: String,
    slug: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    icon_url: Option<String>,
    #[serde(default)]
    client_side: Option<String>,
    #[serde(default)]
    server_side: Option<String>,
    #[serde(default)]
    project_type: String,
}

#[derive(Deserialize)]
struct ProjectResp {
    id: String,
    slug: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    icon_url: Option<String>,
    #[serde(default)]
    client_side: Option<String>,
    #[serde(default)]
    server_side: Option<String>,
    #[serde(default)]
    project_type: String,
}

fn page_url(kind: &str, slug: &str) -> String {
    format!("https://modrinth.com/{}/{slug}", if kind.is_empty() { "mod" } else { kind })
}

pub async fn search(c: &reqwest::Client, q: &SearchQuery) -> Result<SearchPage> {
    let resp = c
        .get(format!("{BASE}/search"))
        .query(&[
            ("query", q.text.clone()),
            ("facets", build_facets(q)),
            ("limit", q.limit.to_string()),
            ("offset", q.offset.to_string()),
            ("index", "relevance".to_string()),
        ])
        .send()
        .await?
        .error_for_status()?;
    let r: SearchResp = resp.json().await?;
    let items = r
        .hits
        .into_iter()
        .map(|h| StoreProject {
            source: Source::Modrinth,
            page_url: page_url(&h.project_type, &h.slug),
            id: h.project_id,
            slug: h.slug,
            title: h.title,
            description: h.description,
            author: h.author,
            downloads: h.downloads,
            icon_url: h.icon_url,
            client_side: h.client_side,
            server_side: h.server_side,
            allow_distribution: true,
        })
        .collect();
    Ok(SearchPage { items, total: r.total_hits })
}

pub async fn project(c: &reqwest::Client, id_or_slug: &str) -> Result<StoreProject> {
    let p: ProjectResp = http::get_json(c, &format!("{BASE}/project/{id_or_slug}")).await?;
    Ok(StoreProject {
        source: Source::Modrinth,
        page_url: page_url(&p.project_type, &p.slug),
        id: p.id,
        slug: p.slug,
        title: p.title,
        description: p.description,
        author: String::new(),
        downloads: p.downloads,
        icon_url: p.icon_url,
        client_side: p.client_side,
        server_side: p.server_side,
        allow_distribution: true,
    })
}

#[derive(Deserialize)]
struct VersionResp {
    id: String,
    project_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version_type: String,
    #[serde(default)]
    game_versions: Vec<String>,
    #[serde(default)]
    loaders: Vec<String>,
    #[serde(default)]
    files: Vec<VFile>,
    #[serde(default)]
    dependencies: Vec<Dep>,
}

#[derive(Deserialize)]
struct VFile {
    url: String,
    filename: String,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    hashes: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Dep {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    dependency_type: String,
}

fn convert_versions(list: Vec<VersionResp>) -> Vec<StoreFile> {
    list.into_iter()
        .filter_map(|v| {
            let file = v.files.iter().find(|f| f.primary).or_else(|| v.files.first())?;
            Some(StoreFile {
                source: Source::Modrinth,
                project_id: v.project_id.clone(),
                file_id: v.id.clone(),
                version_name: v.name.clone(),
                file_name: file.filename.clone(),
                url: Some(file.url.clone()),
                sha1: file.hashes.get("sha1").cloned(),
                size: file.size,
                game_versions: v.game_versions.clone(),
                loaders: v.loaders.clone(),
                release: match v.version_type.as_str() {
                    "release" => 1,
                    "beta" => 2,
                    _ => 3,
                },
                client_side: None,
                server_side: None,
                required_deps: v
                    .dependencies
                    .iter()
                    .filter(|d| d.dependency_type == "required")
                    .filter_map(|d| d.project_id.clone())
                    .collect(),
            })
        })
        .collect()
}

/// Версии проекта (новые первыми — так отдаёт API).
pub async fn files(
    c: &reqwest::Client,
    project: &str,
    mc: Option<&str>,
    loader: Option<Loader>,
    plugin_loaders: Option<&[&str]>,
) -> Result<Vec<StoreFile>> {
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(pl) = plugin_loaders {
        params.push(("loaders", serde_json::to_string(pl)?));
    } else if let Some(l) = loader {
        let names = loader_names(l);
        if !names.is_empty() {
            params.push(("loaders", serde_json::to_string(&names)?));
        }
    }
    if let Some(v) = mc {
        params.push(("game_versions", serde_json::to_string(&[v])?));
    }
    let list: Vec<VersionResp> = c
        .get(format!("{BASE}/project/{project}/version"))
        .query(&params)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(convert_versions(list))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facets() {
        let q = SearchQuery {
            text: "sodium".into(),
            mc_version: Some("1.20.1".into()),
            loader: Some(Loader::Fabric),
            kind: ProjectKind::Mod,
            offset: 0,
            limit: 10,
            plugin_core: None,
            server_only: false,
        };
        assert_eq!(build_facets(&q), r#"[["project_type:mod"],["versions:1.20.1"],["categories:fabric"]]"#);
        let q2 = SearchQuery { kind: ProjectKind::Shader, loader: Some(Loader::Forge), mc_version: None, ..q };
        assert_eq!(build_facets(&q2), r#"[["project_type:shader"]]"#);
        // плагины Paper: только платформы paper/spigot/bukkit + версия, без project_type
        let qp = SearchQuery {
            kind: ProjectKind::Plugin,
            plugin_core: Some(crate::server::ServerCore::Paper),
            mc_version: Some("1.20.4".into()),
            loader: None,
            ..q2.clone()
        };
        assert_eq!(build_facets(&qp), r#"[["categories:paper","categories:spigot","categories:bukkit"],["versions:1.20.4"]]"#);
        // моды для сервера: только server_side required/optional
        let qs = SearchQuery { kind: ProjectKind::Mod, server_only: true, mc_version: None, loader: Some(Loader::Fabric), ..q2 };
        assert_eq!(build_facets(&qs), r#"[["project_type:mod"],["categories:fabric"],["server_side:required","server_side:optional"]]"#);
    }

    #[test]
    fn parse_versions() {
        let json = r#"[{"id":"v1","project_id":"P1","name":"1.0","version_type":"release","game_versions":["1.20.1"],"loaders":["fabric"],
          "files":[{"url":"https://cdn.modrinth.com/a.jar","filename":"a.jar","primary":true,"size":10,"hashes":{"sha1":"abc","sha512":"x"}}],
          "dependencies":[{"project_id":"P2","dependency_type":"required"},{"project_id":"P3","dependency_type":"optional"},{"version_id":"zz","dependency_type":"required"}]}]"#;
        let list: Vec<VersionResp> = serde_json::from_str(json).unwrap();
        let f = convert_versions(list);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].sha1.as_deref(), Some("abc"));
        assert_eq!(f[0].required_deps, vec!["P2"]);
        assert_eq!(f[0].release, 1);
    }

    #[test]
    fn parse_search() {
        let json = r#"{"hits":[{"project_id":"AANobbMI","slug":"sodium","title":"Sodium","description":"d","author":"jellysquid3",
          "downloads":123,"icon_url":null,"client_side":"required","server_side":"unsupported","project_type":"mod"}],"total_hits":1}"#;
        let r: SearchResp = serde_json::from_str(json).unwrap();
        assert_eq!(r.hits[0].server_side.as_deref(), Some("unsupported"));
        assert_eq!(page_url(&r.hits[0].project_type, &r.hits[0].slug), "https://modrinth.com/mod/sodium");
    }
}
