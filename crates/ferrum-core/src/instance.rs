use crate::i18n::tr;
use crate::tf;
use crate::loaders::Loader;
use crate::mods::Side;
use crate::paths::Paths;
use crate::util::{now_secs, slugify};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Профиль игры: версия + загрузчик + свои настройки + папка с модами/мирами.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    /// Имя папки в `versions/`, которую реально запускаем.
    pub version_id: String,
    #[serde(default)]
    pub memory_mb: Option<u32>,
    #[serde(default)]
    pub java_path: Option<String>,
    #[serde(default)]
    pub jvm_args: Option<String>,
    #[serde(default)]
    pub resolution: Option<(u32, u32)>,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub created: u64,
    /// Ручные настройки стороны мода: имя файла → сторона.
    #[serde(default)]
    pub mod_overrides: HashMap<String, Side>,
    /// Если сборка поставлена из каталога авторских сборок: её id и время выпуска установленной версии.
    #[serde(default)]
    pub pack_id: Option<String>,
    #[serde(default)]
    pub pack_updated: u64,
    /// Сборка заведена для игры с другом: его ключ. Моды и настройки в ней подгоняются под его мир.
    #[serde(default)]
    pub join_host: Option<String>,
}

pub fn instance_dir(paths: &Paths, id: &str) -> PathBuf {
    paths.instances_dir().join(id)
}
pub fn game_dir(paths: &Paths, id: &str) -> PathBuf {
    instance_dir(paths, id).join("minecraft")
}
pub fn mods_dir(paths: &Paths, id: &str) -> PathBuf {
    game_dir(paths, id).join("mods")
}
/// Папка содержимого сборки по виду: моды, ресурспаки или шейдеры.
pub fn content_dir(paths: &Paths, id: &str, kind: crate::store::ProjectKind) -> PathBuf {
    use crate::store::ProjectKind;
    match kind {
        ProjectKind::ResourcePack => game_dir(paths, id).join("resourcepacks"),
        ProjectKind::Shader => game_dir(paths, id).join("shaderpacks"),
        ProjectKind::World => game_dir(paths, id).join("saves"),
        _ => mods_dir(paths, id),
    }
}

/// Манифест установленного из магазина для этого вида содержимого.
pub fn content_manifest_path(paths: &Paths, id: &str, kind: crate::store::ProjectKind) -> PathBuf {
    use crate::store::ProjectKind;
    match kind {
        ProjectKind::ResourcePack => instance_dir(paths, id).join("resourcepacks-manifest.json"),
        ProjectKind::Shader => instance_dir(paths, id).join("shaderpacks-manifest.json"),
        ProjectKind::World => instance_dir(paths, id).join("worlds-manifest.json"),
        _ => mods_manifest_path(paths, id),
    }
}

pub fn mods_manifest_path(paths: &Paths, id: &str) -> PathBuf {
    instance_dir(paths, id).join("ferrum-mods.json")
}

pub fn icon_path(paths: &Paths, id: &str) -> PathBuf {
    instance_dir(paths, id).join("icon.png")
}

/// Сохраняет картинку как аватар сборки: квадрат 128×128 PNG (png/jpg/webp на входе).
pub fn set_icon_from_bytes(paths: &Paths, id: &str, bytes: &[u8]) -> Result<()> {
    let img = image::load_from_memory(bytes).map_err(|e| anyhow::anyhow!("{}", tf!("не удалось прочитать картинку: {}", e)))?;
    let sq = img.resize_to_fill(128, 128, image::imageops::FilterType::Lanczos3);
    std::fs::create_dir_all(instance_dir(paths, id))?;
    sq.save_with_format(icon_path(paths, id), image::ImageFormat::Png)
        .map_err(|e| anyhow::anyhow!("{}", tf!("не удалось сохранить иконку: {}", e)))?;
    Ok(())
}

pub fn set_icon_from_file(paths: &Paths, id: &str, file: &std::path::Path) -> Result<()> {
    let len = std::fs::metadata(file)?.len();
    if len > 25 * 1024 * 1024 {
        bail!("{}", tf!("картинка слишком большая ({} МБ)", len / 1024 / 1024));
    }
    set_icon_from_bytes(paths, id, &std::fs::read(file)?)
}

pub type Rgba = ([usize; 2], Vec<u8>);

fn decode_rgba(img: image::DynamicImage) -> Rgba {
    let rgba = img.to_rgba8();
    ([rgba.width() as usize, rgba.height() as usize], rgba.into_raw())
}

/// Миниатюра из байтов картинки (png/jpg/webp/gif) для значков проектов в магазине.
pub fn decode_thumbnail(bytes: &[u8], side: u32) -> Option<Rgba> {
    image::load_from_memory(bytes).ok().map(|i| decode_rgba(i.thumbnail(side, side)))
}

/// Иконка сборки в виде RGBA-пикселей для показа в интерфейсе.
pub fn load_icon_rgba(paths: &Paths, id: &str) -> Option<Rgba> {
    image::open(icon_path(paths, id)).ok().map(decode_rgba)
}

/// Предпросмотр произвольной картинки (уменьшенный до 160 px по большей стороне).
pub fn load_image_preview(file: &std::path::Path) -> Option<Rgba> {
    image::open(file).ok().map(|i| decode_rgba(i.thumbnail(160, 160)))
}

pub fn list(paths: &Paths) -> Vec<Instance> {
    let mut out: Vec<Instance> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(paths.instances_dir()) {
        for e in rd.flatten() {
            let f = e.path().join("instance.json");
            if let Ok(s) = std::fs::read_to_string(f) {
                if let Ok(i) = serde_json::from_str::<Instance>(&s) {
                    out.push(i);
                }
            }
        }
    }
    out.sort_by(|a, b| b.created.cmp(&a.created).then(a.name.cmp(&b.name)));
    out
}

pub fn save(paths: &Paths, inst: &Instance) -> Result<()> {
    let dir = instance_dir(paths, &inst.id);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("instance.json"), serde_json::to_string_pretty(inst)?)?;
    Ok(())
}

pub fn create(
    paths: &Paths,
    name: &str,
    mc_version: &str,
    loader: Loader,
    loader_version: Option<String>,
    version_id: &str,
) -> Result<Instance> {
    let name = name.trim();
    if name.is_empty() {
        bail!("{}", tr("укажите название сборки"));
    }
    let base = slugify(name, "instance");
    let mut id = base.clone();
    let mut n = 2;
    while instance_dir(paths, &id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    let inst = Instance {
        id: id.clone(),
        name: name.to_string(),
        mc_version: mc_version.to_string(),
        loader,
        loader_version,
        version_id: version_id.to_string(),
        memory_mb: None,
        java_path: None,
        jvm_args: None,
        resolution: None,
        fullscreen: false,
        created: now_secs(),
        mod_overrides: HashMap::new(),
        pack_id: None,
        pack_updated: 0,
        join_host: None,
    };
    if loader != Loader::Vanilla { std::fs::create_dir_all(mods_dir(paths, &id))?; }
    save(paths, &inst)?;
    Ok(inst)
}

pub fn delete(paths: &Paths, id: &str) -> Result<()> {
    let dir = instance_dir(paths, id);
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_roundtrip() {
        let root = std::env::temp_dir().join(format!("ferrum-test-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        let inst = create(&paths, "Ic", "1.20.1", Loader::Vanilla, None, "1.20.1").unwrap();
        assert!(load_icon_rgba(&paths, &inst.id).is_none());
        // картинка 300x200 → квадрат 128x128
        let img = image::RgbaImage::from_pixel(300, 200, image::Rgba([200, 50, 50, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).write_to(&mut png, image::ImageFormat::Png).unwrap();
        set_icon_from_bytes(&paths, &inst.id, png.get_ref()).unwrap();
        let (size, px) = load_icon_rgba(&paths, &inst.id).unwrap();
        assert_eq!(size, [128, 128]);
        assert_eq!(px.len(), 128 * 128 * 4);
        assert!(set_icon_from_bytes(&paths, &inst.id, b"not an image").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_list_delete() {
        let root = std::env::temp_dir().join(format!("ferrum-test-inst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        let a = create(&paths, "Моя сборка", "1.20.1", Loader::Fabric, Some("0.15.11".into()), "fabric-loader-0.15.11-1.20.1").unwrap();
        let b = create(&paths, "Моя сборка", "1.7.10", Loader::Forge, None, "x").unwrap();
        assert_eq!(a.id, "instance");
        assert_eq!(b.id, "instance-2");
        assert_eq!(list(&paths).len(), 2);
        assert!(mods_dir(&paths, &a.id).exists());
        assert!(mods_dir(&paths, &b.id).exists());

        // Отдельно проверяем чистое создание Vanilla: папки mods не должно быть.
        let vanilla_paths = Paths::at(&root.join("vanilla-only"));
        let vanilla = create(&vanilla_paths, "Vanilla", "1.21.1", Loader::Vanilla, None, "1.21.1").unwrap();
        assert!(!mods_dir(&vanilla_paths, &vanilla.id).exists());

        delete(&paths, &a.id).unwrap();
        assert_eq!(list(&paths).len(), 1);
        assert!(create(&paths, "  ", "1", Loader::Vanilla, None, "1").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
