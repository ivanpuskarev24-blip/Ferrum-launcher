use super::*;
use crate::loaders::Loader;
use serde::Deserialize;
use std::collections::HashMap;

const BASE: &str = "https://api.modrinth.com/v2";
const BETTER_WORLDS_PROJECT_ID: &str = "RTVJw4FT";

fn kind_str(k: ProjectKind) -> &'static str {
    match k {
        ProjectKind::Mod => "mod",
        ProjectKind::Modpack => "modpack",
        ProjectKind::ResourcePack => "resourcepack",
        ProjectKind::Shader => "shader",
        ProjectKind::Plugin => "mod",
        ProjectKind::World => "modpack",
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
        if let Some(l) = q.loader {
            // Quilt запускает и моды Fabric — показываем оба вида
            let names: Vec<&str> = if l == Loader::Quilt { vec!["quilt", "fabric"] } else { l.modrinth_name().into_iter().collect() };
            if !names.is_empty() {
                f.push(names.iter().map(|n| format!("categories:{n}")).collect());
            }
        }
    }
    let cats: Vec<String> = q.categories.iter().filter(|c| !c.is_empty()).map(|c| format!("categories:{c}")).collect();
    if q.categories_any && !cats.is_empty() {
        f.push(cats); // одна группа — условие «или»
    } else {
        f.extend(cats.into_iter().map(|c| vec![c])); // каждая отдельной группой — «и»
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
    #[serde(default)]
    featured_gallery: Option<String>,
    #[serde(default)]
    gallery: Vec<String>,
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
    let mut hits: Vec<Hit> = Vec::new();
    let mut page_offset = q.offset;
    let mut total_hits = 0u64;
    let pages = if q.kind == ProjectKind::World { if q.text.trim().is_empty() { 1 } else { 2 } } else { 1 };
    for _ in 0..pages {
        let limit = if q.kind == ProjectKind::World { 100u32 } else { q.limit };
        let resp = c
            .get(format!("{BASE}/search"))
            .query(&[
                ("query", q.text.clone()),
                ("facets", build_facets(q)),
                ("limit", limit.to_string()),
                ("offset", page_offset.to_string()),
                (
                    "index",
                    match q.sort {
                        SortBy::Relevance => "relevance",
                        SortBy::Downloads => "downloads",
                        SortBy::Updated => "updated",
                        SortBy::Newest => "newest",
                    }
                    .to_string(),
                ),
            ])
            .send()
            .await?
            .error_for_status()?;
        let r: SearchResp = resp.json().await?;
        total_hits = r.total_hits;
        let page_len = r.hits.len() as u32;
        if q.kind != ProjectKind::World {
            hits = r.hits;
            break;
        }
        // У Modrinth нет отдельного project_type для карт: они публикуются как modpack.
        // Проверяем несколько страниц, иначе обычные популярные сборки заполняют первую страницу.
        let page_hits = r.hits;
        let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        let mut tasks = tokio::task::JoinSet::new();
        for (index, hit) in page_hits.iter().enumerate() {
            let (client, id, mc, semaphore) = (c.clone(), hit.project_id.clone(), q.mc_version.clone(), semaphore.clone());
            tasks.spawn(async move {
                let _permit = semaphore.acquire_owned().await.ok();
                (index, is_map_project(&client, &id, mc.as_deref()).await)
            });
        }
        let mut keep = vec![false; page_hits.len()];
        while let Some(joined) = tasks.join_next().await {
            if let Ok((index, is_map)) = joined { keep[index] = is_map; }
        }
        hits.extend(page_hits.into_iter().enumerate().filter_map(|(i, hit)| keep[i].then_some(hit)));
        if hits.len() >= q.limit as usize || page_len == 0 || page_offset.saturating_add(page_len) >= total_hits as u32 {
            break;
        }
        page_offset = page_offset.saturating_add(page_len);
    }
    let items: Vec<StoreProject> = hits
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
            preview_url: h.featured_gallery.clone().or_else(|| h.gallery.first().cloned()),
            gallery: h.gallery.into_iter().take(10).map(|u| GalleryImage { thumb: u.clone(), full: u }).collect(),
        })
        .collect();
    let total = if q.kind == ProjectKind::World { items.len() as u64 } else { total_hits };
    Ok(SearchPage { items, total })
}

#[derive(Deserialize)]
struct BodyResp {
    #[serde(default)]
    body: String,
}

/// Полное описание проекта (Markdown).
pub async fn body(c: &reqwest::Client, id_or_slug: &str) -> Result<String> {
    let r: BodyResp = http::get_json(c, &format!("{BASE}/project/{id_or_slug}")).await?;
    Ok(r.body)
}

#[derive(Deserialize)]
struct CatResp {
    name: String,
    #[serde(default)]
    project_type: String,
}

pub async fn categories(c: &reqwest::Client, kind: ProjectKind) -> Result<Vec<Category>> {
    let list: Vec<CatResp> = http::get_json(c, &format!("{BASE}/tag/category")).await?;
    let want = kind_str(kind);
    let mut out: Vec<Category> =
        list.into_iter().filter(|x| x.project_type == want).map(|x| Category { name: pretty_slug(&x.name), id: x.name }).collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Опознаёт файлы по sha1: хэш → (id проекта, id версии).
pub async fn identify(c: &reqwest::Client, hashes: &[String]) -> Result<HashMap<String, (String, String)>> {
    let body = serde_json::json!({ "hashes": hashes, "algorithm": "sha1" });
    let v: serde_json::Value = c
        .post(format!("{BASE}/version_files"))
        .timeout(std::time::Duration::from_secs(30))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(parse_version_files(&v))
}

/// Тот же файл на Modrinth: sha1 → (ссылка на скачивание, имя файла). Нужен, когда автор запретил выдачу
/// файла через API CurseForge, но сам выложил идентичный файл (по хэшу) на Modrinth.
pub async fn urls_by_sha1(c: &reqwest::Client, hashes: &[String]) -> Result<HashMap<String, (String, String)>> {
    if hashes.is_empty() {
        return Ok(HashMap::new());
    }
    let body = serde_json::json!({ "hashes": hashes, "algorithm": "sha1" });
    let v: serde_json::Value = c
        .post(format!("{BASE}/version_files"))
        .timeout(std::time::Duration::from_secs(30))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(parse_file_urls(&v))
}

pub fn parse_file_urls(v: &serde_json::Value) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    if let Some(o) = v.as_object() {
        for (hash, ver) in o {
            for f in ver["files"].as_array().into_iter().flatten() {
                if f["hashes"]["sha1"].as_str().map(|h| h.eq_ignore_ascii_case(hash)).unwrap_or(false) {
                    if let (Some(u), Some(n)) = (f["url"].as_str(), f["filename"].as_str()) {
                        out.insert(hash.clone(), (u.to_string(), n.to_string()));
                    }
                }
            }
        }
    }
    out
}

pub fn parse_version_files(v: &serde_json::Value) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    if let Some(o) = v.as_object() {
        for (hash, ver) in o {
            if let (Some(p), Some(id)) = (ver["project_id"].as_str(), ver["id"].as_str()) {
                out.insert(hash.clone(), (p.to_string(), id.to_string()));
            }
        }
    }
    out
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
        preview_url: None,
        gallery: Vec::new(),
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

fn is_better_world_pack(versions: &[VersionResp]) -> bool {
    versions.iter().any(|version| {
        version.dependencies.iter().any(|dependency| {
            dependency.project_id.as_deref() == Some(BETTER_WORLDS_PROJECT_ID)
                && dependency.dependency_type == "required"
        })
    })
}

async fn is_map_project(c: &reqwest::Client, id: &str, mc: Option<&str>) -> bool {
    let mut request = c.get(format!("{BASE}/project/{id}/version"));
    if let Some(version) = mc {
        let Ok(value) = serde_json::to_string(&[version]) else { return false };
        request = request.query(&[("game_versions", value)]);
    }
    let Ok(response) = request.send().await else { return false };
    let Ok(response) = response.error_for_status() else { return false };
    let Ok(versions) = response.json::<Vec<VersionResp>>().await else { return false };
    is_better_world_pack(&versions)
        || versions.iter().any(|version| version.files.iter().any(|file| file.filename.to_ascii_lowercase().ends_with(".zip")))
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
    fn better_world_marker_identifies_map_projects() {
        let versions: Vec<VersionResp> = serde_json::from_str(r#"[
            {"id":"v1","project_id":"map","dependencies":[{"project_id":"RTVJw4FT","dependency_type":"required"}]},
            {"id":"v2","project_id":"pack","dependencies":[{"project_id":"other","dependency_type":"required"}]}
        ]"#).unwrap();
        assert!(is_better_world_pack(&versions));
        let ordinary: Vec<VersionResp> = serde_json::from_str(r#"[{"id":"v1","project_id":"pack","dependencies":[]}]"#).unwrap();
        assert!(!is_better_world_pack(&ordinary));
        assert_eq!(kind_str(ProjectKind::World), "modpack");
    }

    #[test]
    fn version_files_response() {
        let v: serde_json::Value = serde_json::from_str(r#"{"abc":{"id":"V1","project_id":"P1","name":"x"},"def":{"name":"broken"}}"#).unwrap();
        let m = parse_version_files(&v);
        assert_eq!(m.len(), 1);
        assert_eq!(m["abc"], ("P1".to_string(), "V1".to_string()));
    }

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
            sort: SortBy::Relevance,
            categories: Vec::new(),
            categories_any: false,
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
        let qq = SearchQuery { loader: Some(Loader::Quilt), ..qs.clone() };
        assert_eq!(build_facets(&qq), r#"[["project_type:mod"],["categories:quilt","categories:fabric"],["server_side:required","server_side:optional"]]"#);
        // категория добавляется отдельной группой (И)
        let qc = SearchQuery { categories: vec!["adventure".into()], loader: None, server_only: false, ..qs };
        assert_eq!(build_facets(&qc), r#"[["project_type:mod"],["categories:adventure"]]"#);
        // несколько категорий: все сразу (И) или любая (ИЛИ)
        let qa = SearchQuery { categories: vec!["adventure".into(), "magic".into()], ..qc.clone() };
        assert_eq!(build_facets(&qa), r#"[["project_type:mod"],["categories:adventure"],["categories:magic"]]"#);
        let qo = SearchQuery { categories_any: true, ..qa };
        assert_eq!(build_facets(&qo), r#"[["project_type:mod"],["categories:adventure","categories:magic"]]"#);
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
          "downloads":123,"icon_url":null,"client_side":"required","server_side":"unsupported","project_type":"mod",
          "featured_gallery":"https://cdn/f.png","gallery":["https://cdn/a.png","https://cdn/f.png"]}],"total_hits":1}"#;
        let r: SearchResp = serde_json::from_str(json).unwrap();
        assert_eq!(r.hits[0].server_side.as_deref(), Some("unsupported"));
        assert_eq!(r.hits[0].featured_gallery.as_deref(), Some("https://cdn/f.png"));
        assert_eq!(r.hits[0].gallery.len(), 2);
        assert_eq!(page_url(&r.hits[0].project_type, &r.hits[0].slug), "https://modrinth.com/mod/sodium");
    }

    #[test]
    fn file_urls_match_by_sha1() {
        let v = serde_json::json!({"abc": {"files": [{"url": "https://cdn.modrinth.com/x.jar", "filename": "x.jar", "hashes": {"sha1": "abc"}}, {"url": "u2", "filename": "y.jar", "hashes": {"sha1": "zzz"}}]}});
        let m = parse_file_urls(&v);
        assert_eq!(m.get("abc").map(|x| x.1.as_str()), Some("x.jar"));
        assert_eq!(m.len(), 1);
    }
}
