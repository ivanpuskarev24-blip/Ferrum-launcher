use super::*;
use crate::loaders::Loader;
use serde::Deserialize;

const BASE: &str = "https://api.curseforge.com/v1";
const GAME_ID: u32 = 432;

fn class_id(k: ProjectKind) -> u32 {
    match k {
        ProjectKind::Mod => 6,
        ProjectKind::Modpack => 4471,
        ProjectKind::ResourcePack => 12,
        ProjectKind::Shader => 6552,
        ProjectKind::Plugin => 5, // Bukkit Plugins
        ProjectKind::World => 17, // Minecraft Worlds
    }
}

fn require_key(key: &str) -> Result<()> {
    if key.trim().is_empty() {
        bail!("{}", crate::i18n::tr("для CurseForge нужен API-ключ: получите его на console.curseforge.com и вставьте в настройках"));
    }
    Ok(())
}

fn get(c: &reqwest::Client, key: &str, url: &str) -> reqwest::RequestBuilder {
    c.get(url).header("x-api-key", key).header("Accept", "application/json")
}

#[derive(Deserialize)]
struct Logo {
    #[serde(default, rename = "thumbnailUrl")]
    thumbnail_url: Option<String>,
}
#[derive(Deserialize)]
struct Screenshot {
    #[serde(default)]
    url: String,
    #[serde(default, rename = "thumbnailUrl")]
    thumbnail_url: String,
}
#[derive(Deserialize)]
struct Author {
    #[serde(default)]
    name: String,
}
#[derive(Deserialize)]
struct Links {
    #[serde(default, rename = "websiteUrl")]
    website_url: Option<String>,
}
#[derive(Deserialize)]
struct CfMod {
    id: u64,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default, rename = "downloadCount")]
    download_count: f64,
    #[serde(default, rename = "classId")]
    class_id: u32,
    #[serde(default)]
    logo: Option<Logo>,
    #[serde(default)]
    authors: Vec<Author>,
    #[serde(default, rename = "allowModDistribution")]
    allow_distribution: Option<bool>,
    #[serde(default)]
    links: Option<Links>,
    #[serde(default)]
    screenshots: Vec<Screenshot>,
    #[serde(default)]
    categories: Vec<CfCatRef>,
}
#[derive(Deserialize)]
struct CfCatRef {
    id: u64,
}
#[derive(Deserialize)]
struct Pagination {
    #[serde(default, rename = "totalCount")]
    total_count: u64,
}
#[derive(Deserialize)]
struct SearchResp {
    data: Vec<CfMod>,
    #[serde(default)]
    pagination: Option<Pagination>,
}
#[derive(Deserialize)]
struct OneResp {
    data: CfMod,
}

fn convert_mod(m: CfMod) -> StoreProject {
    let gallery: Vec<GalleryImage> = m
        .screenshots
        .iter()
        .filter(|s| !s.url.is_empty())
        .take(10)
        .map(|s| GalleryImage { thumb: if s.thumbnail_url.is_empty() { s.url.clone() } else { s.thumbnail_url.clone() }, full: s.url.clone() })
        .collect();
    StoreProject {
        preview_url: gallery.first().map(|g| g.thumb.clone()),
        gallery,
        source: Source::CurseForge,
        id: m.id.to_string(),
        page_url: m.links.and_then(|l| l.website_url).unwrap_or_else(|| {
            let section = match m.class_id {
                17 => "minecraft/worlds",
                12 => "minecraft/texture-packs",
                6552 => "minecraft/shaders",
                4471 => "minecraft/modpacks",
                5 => "bukkit-plugins",
                _ => "minecraft/mc-mods",
            };
            format!("https://www.curseforge.com/{section}/{}", m.slug)
        }),
        slug: m.slug,
        title: m.name,
        description: m.summary,
        author: m.authors.first().map(|a| a.name.clone()).unwrap_or_default(),
        downloads: m.download_count as u64,
        icon_url: m.logo.and_then(|l| l.thumbnail_url),
        client_side: None,
        server_side: None,
        allow_distribution: m.allow_distribution.unwrap_or(true),
    }
}

/// Параметр категорий: одна — `categoryId`, несколько — `categoryIds=[1,2]`.
fn category_param(cats: &[String]) -> Option<(&'static str, String)> {
    let ids: Vec<&str> = cats.iter().map(|c| c.as_str()).filter(|c| !c.is_empty()).collect();
    match ids.len() {
        0 => None,
        1 => Some(("categoryId", ids[0].to_string())),
        _ => Some(("categoryIds", format!("[{}]", ids.join(",")))),
    }
}

/// Подстраховка на нашей стороне: подходит ли мод под выбранные категории. Если API не вернул категории
/// мода (пустой список), мод не отбрасывается.
fn categories_match(item: &[u64], want: &[String], any: bool) -> bool {
    let want: Vec<u64> = want.iter().filter_map(|w| w.parse().ok()).collect();
    if want.len() < 2 || item.is_empty() {
        return true;
    }
    if any {
        want.iter().any(|w| item.contains(w))
    } else {
        want.iter().all(|w| item.contains(w))
    }
}

pub async fn search(c: &reqwest::Client, key: &str, q: &SearchQuery) -> Result<SearchPage> {
    require_key(key)?;
    let mut params: Vec<(&str, String)> = vec![
        ("gameId", GAME_ID.to_string()),
        ("classId", class_id(q.kind).to_string()),
        (
            "sortField",
            match q.sort {
                SortBy::Relevance => "2", // популярность
                SortBy::Downloads => "6", // всего скачиваний
                SortBy::Updated => "3",   // последнее обновление
                SortBy::Newest => "11",   // дата выхода
            }
            .into(),
        ),
        ("sortOrder", "desc".into()),
        ("pageSize", q.limit.to_string()),
        ("index", q.offset.to_string()),
    ];
    if !q.text.trim().is_empty() {
        params.push(("searchFilter", q.text.clone()));
    }
    if let Some(v) = &q.mc_version {
        params.push(("gameVersion", v.clone()));
    }
    if let Some(p) = category_param(&q.categories) {
        params.push(p);
    }
    if matches!(q.kind, ProjectKind::Mod | ProjectKind::Modpack) {
        if let Some(t) = q.loader.and_then(|l| l.curseforge_type()) {
            params.push(("modLoaderType", t.to_string()));
        }
    }
    let r: SearchResp = get(c, key, &format!("{BASE}/mods/search"))
        .query(&params)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let total = r.pagination.map(|p| p.total_count).unwrap_or(r.data.len() as u64);
    let items = r
        .data
        .into_iter()
        .filter(|m| categories_match(&m.categories.iter().map(|c| c.id).collect::<Vec<_>>(), &q.categories, q.categories_any))
        .map(convert_mod)
        .collect();
    Ok(SearchPage { items, total })
}

#[derive(Deserialize)]
struct DescResp {
    #[serde(default)]
    data: String,
}

/// Полное описание проекта (HTML).
pub async fn description(c: &reqwest::Client, key: &str, id: &str) -> Result<String> {
    require_key(key)?;
    let r: DescResp = get(c, key, &format!("{BASE}/mods/{id}/description")).send().await?.error_for_status()?.json().await?;
    Ok(r.data)
}

#[derive(Deserialize)]
struct CfCategory {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "parentCategoryId")]
    parent: u64,
    #[serde(default, rename = "isClass")]
    is_class: Option<bool>,
}
#[derive(Deserialize)]
struct CatsResp {
    data: Vec<CfCategory>,
}

/// Категории верхнего уровня для типа проекта.
pub async fn categories(c: &reqwest::Client, key: &str, kind: ProjectKind) -> Result<Vec<Category>> {
    require_key(key)?;
    let class = class_id(kind);
    let r: CatsResp = get(c, key, &format!("{BASE}/categories"))
        .query(&[("gameId", GAME_ID.to_string()), ("classId", class.to_string())])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut out: Vec<Category> = r
        .data
        .into_iter()
        .filter(|x| x.is_class != Some(true) && x.parent as u32 == class)
        .map(|x| Category { id: x.id.to_string(), name: x.name })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Проверка ключа: простой запрос к API. Возвращает понятную причину отказа.
pub async fn check_key(c: &reqwest::Client, key: &str) -> Result<()> {
    require_key(key)?;
    let resp = get(c, key.trim(), &format!("{BASE}/games/{GAME_ID}")).send().await?;
    let code = resp.status();
    if code.is_success() {
        return Ok(());
    }
    if code == reqwest::StatusCode::FORBIDDEN || code == reqwest::StatusCode::UNAUTHORIZED {
        bail!("{}", crate::tf!("CurseForge не принял ключ ({}): проверьте, что скопирован весь ключ целиком (он начинается с $2a$) без пробелов", code));
    }
    bail!("{}", crate::tf!("CurseForge ответил {}", code))
}

pub async fn project(c: &reqwest::Client, key: &str, id: &str) -> Result<StoreProject> {
    require_key(key)?;
    let r: OneResp = get(c, key, &format!("{BASE}/mods/{id}")).send().await?.error_for_status()?.json().await?;
    Ok(convert_mod(r.data))
}

#[derive(Deserialize)]
struct Hash {
    value: String,
    algo: u8,
}
#[derive(Deserialize)]
struct CfDep {
    #[serde(rename = "modId")]
    mod_id: u64,
    #[serde(rename = "relationType")]
    relation_type: u8,
}
#[derive(Deserialize)]
struct CfFile {
    id: u64,
    #[serde(rename = "modId")]
    mod_id: u64,
    #[serde(default, rename = "displayName")]
    display_name: String,
    #[serde(rename = "fileName")]
    file_name: String,
    #[serde(default, rename = "downloadUrl")]
    download_url: Option<String>,
    #[serde(default, rename = "releaseType")]
    release_type: u8,
    #[serde(default, rename = "fileDate")]
    file_date: String,
    #[serde(default, rename = "fileLength")]
    file_length: u64,
    #[serde(default)]
    hashes: Vec<Hash>,
    #[serde(default, rename = "gameVersions")]
    game_versions: Vec<String>,
    #[serde(default)]
    dependencies: Vec<CfDep>,
}
#[derive(Deserialize)]
struct FilesResp {
    data: Vec<CfFile>,
}

fn convert_files(mut list: Vec<CfFile>) -> Vec<StoreFile> {
    list.sort_by(|a, b| b.file_date.cmp(&a.file_date)); // новые первыми
    list.into_iter()
        .map(|f| {
            let has = |t: &str| f.game_versions.iter().any(|g| g.eq_ignore_ascii_case(t));
            let (cs, ss) = match (has("Client"), has("Server")) {
                (true, false) => (Some("required".to_string()), Some("unsupported".to_string())),
                (false, true) => (Some("unsupported".to_string()), Some("required".to_string())),
                _ => (None, None),
            };
            StoreFile {
                source: Source::CurseForge,
                project_id: f.mod_id.to_string(),
                file_id: f.id.to_string(),
                version_name: f.display_name.clone(),
                file_name: f.file_name.clone(),
                url: f.download_url.clone().filter(|u| !u.is_empty()),
                sha1: f.hashes.iter().find(|h| h.algo == 1).map(|h| h.value.clone()),
                size: f.file_length,
                game_versions: f.game_versions.clone(),
                loaders: vec![],
                release: f.release_type.clamp(1, 3),
                client_side: cs,
                server_side: ss,
                required_deps: f.dependencies.iter().filter(|d| d.relation_type == 3).map(|d| d.mod_id.to_string()).collect(),
            }
        })
        .collect()
}

pub async fn files(c: &reqwest::Client, key: &str, mod_id: &str, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<StoreFile>> {
    require_key(key)?;
    let mut params: Vec<(&str, String)> = vec![("pageSize", "50".into())];
    if let Some(v) = mc {
        params.push(("gameVersion", v.to_string()));
    }
    if let Some(t) = loader.and_then(|l| l.curseforge_type()) {
        params.push(("modLoaderType", t.to_string()));
    }
    let r: FilesResp = get(c, key, &format!("{BASE}/mods/{mod_id}/files"))
        .query(&params)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(convert_files(r.data))
}

/// Раздел (classId) каждого проекта: по нему видно, мод это, ресурспак или шейдерпак.
pub async fn classes_by_ids(c: &reqwest::Client, key: &str, ids: &[u64]) -> Result<std::collections::HashMap<u64, u32>> {
    require_key(key)?;
    let mut out = std::collections::HashMap::new();
    for chunk in ids.chunks(100) {
        let r: serde_json::Value = c
            .post(format!("{BASE}/mods"))
            .header("x-api-key", key)
            .header("Accept", "application/json")
            .json(&serde_json::json!({ "modIds": chunk }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        for m in r["data"].as_array().into_iter().flatten() {
            if let (Some(id), Some(class)) = (m["id"].as_u64(), m["classId"].as_u64()) {
                out.insert(id, class as u32);
            }
        }
    }
    Ok(out)
}

/// Пакетный запрос файлов по id (для импорта сборок CurseForge).
pub async fn files_by_ids(c: &reqwest::Client, key: &str, ids: &[u64]) -> Result<Vec<StoreFile>> {
    require_key(key)?;
    let mut out = Vec::new();
    for chunk in ids.chunks(100) {
        let body = serde_json::json!({ "fileIds": chunk });
        let r: FilesResp = c
            .post(format!("{BASE}/mods/files"))
            .header("x-api-key", key)
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        out.extend(convert_files(r.data));
    }
    Ok(out)
}

#[derive(Deserialize)]
struct UrlResp {
    data: Option<String>,
}

/// Для файлов, где `downloadUrl` пуст. Если автор запретил сторонние загрузки — вернёт None/ошибку (403).
pub async fn download_url(c: &reqwest::Client, key: &str, mod_id: &str, file_id: &str) -> Result<Option<String>> {
    require_key(key)?;
    let resp = get(c, key, &format!("{BASE}/mods/{mod_id}/files/{file_id}/download-url")).send().await?;
    if matches!(resp.status(), reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND) {
        return Ok(None);
    }
    let r: UrlResp = resp.error_for_status()?.json().await?;
    Ok(r.data.filter(|u| !u.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worlds_have_their_own_curseforge_class() {
        assert_eq!(class_id(ProjectKind::World), 17);
    }

    #[test]
    fn category_params_and_filter() {
        assert_eq!(category_param(&[]), None);
        assert_eq!(category_param(&["".into()]), None);
        assert_eq!(category_param(&["423".into()]), Some(("categoryId", "423".into())));
        assert_eq!(category_param(&["423".into(), "412".into()]), Some(("categoryIds", "[423,412]".into())));
        let want = vec!["1".to_string(), "2".to_string()];
        assert!(categories_match(&[1, 2, 3], &want, false));
        assert!(!categories_match(&[1, 3], &want, false));
        assert!(categories_match(&[1, 3], &want, true));
        assert!(!categories_match(&[3], &want, true));
        assert!(categories_match(&[], &want, false), "нет данных о категориях — не отбрасываем");
        assert!(categories_match(&[9], &["1".to_string()], false), "одну категорию фильтрует сервер");
    }

    #[test]
    fn parse_search_and_files() {
        let s = r#"{"data":[{"id":238222,"slug":"jei","name":"Just Enough Items","summary":"s","downloadCount":1.5e8,
           "logo":{"thumbnailUrl":"https://x/t.png"},"authors":[{"name":"mezz"}],"allowModDistribution":true,
           "links":{"websiteUrl":"https://www.curseforge.com/minecraft/mc-mods/jei"},
           "screenshots":[{"id":1,"url":"https://x/full.png","thumbnailUrl":"https://x/thumb.png"}]}],"pagination":{"totalCount":42}}"#;
        let r: SearchResp = serde_json::from_str(s).unwrap();
        let p = convert_mod(r.data.into_iter().next().unwrap());
        assert_eq!((p.id.as_str(), p.author.as_str(), p.downloads), ("238222", "mezz", 150_000_000));
        assert_eq!(p.preview_url.as_deref(), Some("https://x/thumb.png"));
        assert_eq!(p.gallery[0].full, "https://x/full.png");

        let f = r#"{"data":[
          {"id":1,"modId":9,"displayName":"old","fileName":"old.jar","downloadUrl":"https://edge/old.jar","releaseType":1,"fileDate":"2023-01-01T00:00:00Z","fileLength":5,
           "hashes":[{"value":"aa","algo":1},{"value":"bb","algo":2}],"gameVersions":["1.20.1","Forge","Client"],"dependencies":[{"modId":77,"relationType":3},{"modId":78,"relationType":2}]},
          {"id":2,"modId":9,"displayName":"new","fileName":"new.jar","downloadUrl":null,"releaseType":2,"fileDate":"2024-01-01T00:00:00Z","fileLength":6,"hashes":[],"gameVersions":["1.20.1"],"dependencies":[]}]}"#;
        let r: FilesResp = serde_json::from_str(f).unwrap();
        let v = convert_files(r.data);
        assert_eq!(v[0].file_name, "new.jar");
        assert!(v[0].url.is_none());
        assert_eq!(v[1].sha1.as_deref(), Some("aa"));
        assert_eq!(v[1].server_side.as_deref(), Some("unsupported"));
        assert_eq!(v[1].required_deps, vec!["77"]);
        // лучший — самый свежий релиз, а не бета
        assert_eq!(best_file(&v).unwrap().file_name, "old.jar");
    }
}
