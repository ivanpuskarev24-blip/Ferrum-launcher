use super::*;
use crate::i18n::tr;
use crate::tf;
use crate::mods::scan::ModInfo;
use crate::mods::Side;
use regex::Regex;
use std::collections::{BTreeMap, HashMap};

macro_rules! re {
    ($p:expr) => {{
        static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        R.get_or_init(|| Regex::new($p).unwrap())
    }};
}

const IGNORED_FRAME_PREFIXES: &[&str] = &[
    "java/", "javax/", "jdk/", "sun/", "net/minecraft/", "net/minecraftforge/", "net/neoforged/", "cpw/",
    "org/spongepowered/", "com/mojang/", "net/fabricmc/", "org/quiltmc/", "io/netty/", "org/apache/",
    "com/google/", "it/unimi/", "org/lwjgl/", "cpw/mods/",
];

const BUILTIN_IDS: &[&str] = &["minecraft", "forge", "neoforge", "fabricloader", "fabric-loader", "java", "fml", "quilt_loader"];

fn find_by_id<'a>(mods: &'a [ModInfo], id: &str) -> Option<&'a ModInfo> {
    mods.iter().find(|m| m.mod_id.as_deref().map(|x| x.eq_ignore_ascii_case(id)).unwrap_or(false))
}

fn installed(ctx: &CrashContext, id: &str) -> bool {
    ctx.mods.iter().any(|m| m.enabled && m.mod_id.as_deref().map(|x| x.eq_ignore_ascii_case(id)).unwrap_or(false))
}

fn finding(id: &'static str, title: impl Into<String>, details: impl Into<String>, c: Confidence, actions: Vec<Action>) -> Finding {
    Finding { id, title: title.into(), details: details.into(), confidence: c, actions }
}

fn advice(id: &'static str, title: &str, text: &str) -> Finding {
    finding(id, title, text, Confidence::High, vec![Action::Advice { text: text.to_string() }])
}

/// Кто из установленных модов «виноват» по строкам стека (`at com.foo.Bar.method(`).
/// Пакеты, встречающиеся в нескольких jar (встроенные библиотеки), игнорируются.
pub fn suspects<'a>(text: &str, mods: &'a [ModInfo]) -> Vec<(&'a ModInfo, usize)> {
    let mut owner: HashMap<&str, Option<usize>> = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        if !m.enabled {
            continue;
        }
        for p in &m.packages {
            match owner.get(p.as_str()) {
                None => {
                    owner.insert(p.as_str(), Some(i));
                }
                Some(Some(j)) if *j != i => {
                    owner.insert(p.as_str(), None);
                }
                _ => {}
            }
        }
    }
    let frame = re!(r"\bat ([\w$]+(?:\.[\w$]+)+)\.[\w$<>]+\(");
    let mut counts: HashMap<usize, usize> = HashMap::new();
    let mut order: Vec<usize> = Vec::new();
    for c in frame.captures_iter(text) {
        let class = c[1].replace('.', "/");
        if IGNORED_FRAME_PREFIXES.iter().any(|p| class.starts_with(p)) {
            continue;
        }
        let segs: Vec<&str> = class.split('/').collect();
        let max = 3.min(segs.len().saturating_sub(1));
        for n in (1..=max).rev() {
            let pre = segs[..n].join("/");
            match owner.get(pre.as_str()) {
                Some(Some(i)) => {
                    let e = counts.entry(*i).or_insert(0);
                    if *e == 0 {
                        order.push(*i);
                    }
                    *e += 1;
                    break;
                }
                Some(None) => break,
                None => {}
            }
        }
    }
    let mut v: Vec<(usize, usize)> = order.iter().map(|i| (*i, counts[i])).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.into_iter().map(|(i, n)| (&mods[i], n)).collect()
}

fn rule_java(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if text.contains("UnsupportedClassVersionError") {
        if let Some(c) = re!(r"class file version (\d+)\.\d+").captures(text) {
            let v: u32 = c[1].parse().unwrap_or(0);
            if v > 44 {
                let need = v - 44;
                if ctx.java_major.map(|j| j < need).unwrap_or(true) {
                    out.push(finding(
                        "java-too-old",
                        tf!("Нужна Java {} или новее", need),
                        tf!("Игра или мод скомпилированы под Java {}, а запущено на более старой.", need),
                        Confidence::High,
                        vec![Action::UseJava { major: need }],
                    ));
                }
            }
        }
    }
    if re!(r"Unsupported class file major version \d+").is_match(text) {
        let req = ctx.required_java.unwrap_or(if ctx.mc_version.starts_with("1.7") || ctx.mc_version.starts_with("1.12") { 8 } else { 17 });
        out.push(finding(
            "java-too-new",
            tf!("Эта сборка не работает на такой новой Java — нужна Java {}", req),
            tr("Загрузчик/мод не понимает байткод новой Java."),
            Confidence::High,
            vec![Action::UseJava { major: req }],
        ));
    }
    if text.contains("cannot be cast to") && text.contains("URLClassLoader") && text.contains("jdk.internal.loader") {
        out.push(finding(
            "java-9-legacy",
            tr("Старый Forge не запускается на Java 9+"),
            tr("Для Minecraft ≤ 1.12.2 нужна именно Java 8."),
            Confidence::High,
            vec![Action::UseJava { major: 8 }],
        ));
    }
}

fn rule_memory(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if re!(r"java\.lang\.OutOfMemoryError: (Java heap space|GC overhead limit exceeded)").is_match(text) {
        let target = (ctx.memory_mb * 3 / 2 / 512 * 512).max(ctx.memory_mb + 1024).min(ctx.max_memory_mb / 512 * 512);
        if target > ctx.memory_mb {
            out.push(finding(
                "oom",
                tr("Не хватает оперативной памяти"),
                tf!("Выделено {} МБ — увеличим до {} МБ.", ctx.memory_mb, target),
                Confidence::High,
                vec![Action::SetMemory { mb: target }],
            ));
        } else {
            out.push(advice(
                "oom-max",
                &tr("Не хватает памяти, а выделено уже максимум"),
                &tr("Закройте другие программы, уменьшите дальность прорисовки или количество модов — выделить больше памяти нельзя."),
            ));
        }
    }
    if text.contains("Could not reserve enough space") || text.contains("Invalid maximum heap size") {
        let target = (ctx.memory_mb / 2 / 512 * 512).max(1024);
        out.push(finding(
            "heap-reserve",
            tr("Нельзя выделить столько памяти"),
            tf!("Система не смогла выделить {} МБ — снизим до {} МБ.", ctx.memory_mb, target),
            Confidence::High,
            vec![Action::SetMemory { mb: target }],
        ));
    }
    if let Some(c) = re!(r"Unrecognized VM option '([^']+)'").captures(text) {
        let opt = c[1].trim_start_matches(['+', '-']).to_string();
        out.push(finding(
            "bad-jvm-arg",
            tf!("Неизвестный параметр JVM «{}»", opt),
            tr("Параметр не поддерживается этой версией Java — уберём его из аргументов запуска."),
            Confidence::High,
            vec![Action::RemoveJvmArg { arg: opt }],
        ));
    }
}

fn rule_fabric_deps(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    let mut deps: BTreeMap<String, Option<String>> = BTreeMap::new();
    for c in re!(r"Install ([\w.\-]+),\s*(?:any version|version [^\s,]+(?: or later)?)").captures_iter(text) {
        deps.entry(c[1].to_string()).or_insert(None);
    }
    for c in re!(r"\(([\w.\-]+)\)[^\n]*?requires [^\n]*? of (?:mod )?(?:'[^']*' \()?([\w.\-]+)\)?, which is missing")
        .captures_iter(text)
    {
        deps.insert(c[2].to_string(), Some(c[1].to_string()));
    }
    for (dep, by) in deps {
        if BUILTIN_IDS.contains(&dep.as_str()) || installed(ctx, &dep) {
            continue;
        }
        out.push(finding(
            "missing-dep",
            tf!("Не хватает мода-зависимости: {}", dep),
            match &by {
                Some(b) => tf!("Мод «{}» требует «{}», но он не установлен.", b, dep),
                None => tf!("Загрузчик сообщает, что нужно установить «{}».", dep),
            },
            Confidence::High,
            vec![Action::InstallDependency { mod_id: dep, required_by: by }],
        ));
    }
    for c in re!(r"\(([\w.\-]+)\)[^\n]*?requires[^\n]*?\bminecraft\b[^\n]*?wrong version is present").captures_iter(text) {
        if let Some(m) = find_by_id(&ctx.mods, &c[1]) {
            out.push(finding(
                "wrong-mc",
                tf!("Мод «{}» не подходит для Minecraft {}", m.display_name(), ctx.mc_version),
                tr("Мод собран под другую версию игры."),
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: tr("версия Minecraft не подходит") }],
            ));
        }
    }
}

fn rule_forge_deps(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    let mut seen: Vec<String> = Vec::new();
    for c in re!(r"Mod ID: '([\w.\-]+)', Requested by: '([\w.\-]+)', Expected range: '([^']*)', Actual version: '([^']*)'")
        .captures_iter(text)
    {
        let (dep, by, range, actual) = (c[1].to_string(), c[2].to_string(), c[3].to_string(), c[4].to_string());
        let key = format!("{dep}<{by}");
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let is_core = matches!(dep.as_str(), "minecraft" | "forge" | "neoforge");
        if actual.contains("MISSING") {
            if !installed(ctx, &dep) {
                out.push(finding(
                    "missing-dep",
                    tf!("Не хватает мода-зависимости: {}", dep),
                    tf!("Мод «{}» требует «{}» {}, но он не установлен.", by, dep, range),
                    Confidence::High,
                    vec![Action::InstallDependency { mod_id: dep, required_by: Some(by) }],
                ));
            }
        } else if is_core {
            let mut actions = vec![];
            if let Some(m) = find_by_id(&ctx.mods, &by) {
                actions.push(Action::DisableMod { file_name: m.file_name.clone(), why: tf!("требует {} {}", dep, range) });
            }
            out.push(finding(
                "wrong-core",
                tf!("Мод «{}» не подходит: нужен {} {}, а стоит {}", by, dep, range, actual),
                tr("Версия мода не совпадает с версией игры/загрузчика."),
                Confidence::Medium,
                actions,
            ));
        } else {
            out.push(advice(
                "dep-version",
                &tf!("Неподходящая версия «{}»", dep),
                &tf!("Мод «{}» требует «{}» {}, установлено {}. Обновите или замените «{}».", by, dep, range, actual, dep),
            ));
        }
    }
    for c in re!(r"Mod (\S+) requires (\S+) \S+ or above\s*(?:\r?\n)?\s*Currently, \S+ is not installed").captures_iter(text) {
        let (by, dep) = (c[1].to_string(), c[2].to_string());
        if installed(ctx, &dep) || BUILTIN_IDS.contains(&dep.as_str()) {
            continue;
        }
        out.push(finding(
            "missing-dep",
            tf!("Не хватает мода-зависимости: {}", dep),
            tf!("Мод «{}» требует «{}», но он не установлен.", by, dep),
            Confidence::High,
            vec![Action::InstallDependency { mod_id: dep, required_by: Some(by) }],
        ));
    }
}

fn rule_legacy_missing(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    let mut found = false;
    for c in re!(r"(?m)Mod (.+?) \(([^)]*)\) requires \[(.+)\]\s*$").captures_iter(text) {
        let by = if c[2].trim().is_empty() { c[1].to_string() } else { c[2].to_string() };
        let list = c[3].to_string();
        let mut ids: Vec<String> = re!(r"([A-Za-z0-9_.\-]+)@").captures_iter(&list).map(|x| x[1].to_string()).collect();
        if ids.is_empty() {
            ids = list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
        for dep in ids {
            found = true;
            let low = dep.to_lowercase();
            if matches!(low.as_str(), "forge" | "fml" | "minecraft") {
                out.push(advice(
                    "legacy-forge-version",
                    &tr("Нужна другая версия Forge"),
                    &tf!("Мод «{}» требует {} другой версии — поставьте подходящий Forge.", by, dep),
                ));
            } else if !installed(ctx, &dep) {
                out.push(finding(
                    "missing-dep",
                    tf!("Не хватает мода-зависимости: {}", dep),
                    tf!("Мод «{}» требует «{}», но он не установлен.", by, dep),
                    Confidence::High,
                    vec![Action::InstallDependency { mod_id: dep, required_by: Some(by.clone()) }],
                ));
            }
        }
    }
    if !found && text.contains("MissingModsException") {
        out.push(advice(
            "missing-mods",
            &tr("Не хватает модов-зависимостей"),
            &tr("Forge сообщает об отсутствующих модах — посмотрите строку MissingModsException в логе и установите перечисленные моды."),
        ));
    }
}

fn rule_server_client_class(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if ctx.side != GameSide::Server {
        return;
    }
    let hit = re!(r"for invalid dist DEDICATED_SERVER|NoClassDefFoundError: net/minecraft/client/|ClassNotFoundException: net\.minecraft\.client\.|in environment type SERVER|Client side only")
        .is_match(text);
    if !hit {
        return;
    }
    let s = suspects(text, &ctx.mods);
    if let Some((top, n)) = s.first() {
        let clear = s.get(1).map(|x| *n > x.1).unwrap_or(true);
        out.push(finding(
            "client-mod-on-server",
            tf!("Клиентский мод на сервере: «{}»", top.display_name()),
            tr("Мод использует классы клиента Minecraft, которых нет на сервере. Уберём его с сервера и запомним, что он клиентский."),
            if clear { Confidence::High } else { Confidence::Medium },
            vec![Action::MarkClientOnly { file_name: top.file_name.clone() }],
        ));
    } else {
        out.push(advice(
            "client-mod-unknown",
            &tr("На сервере есть клиентский мод"),
            &tr("В логе видно обращение к клиентским классам, но найти мод по стеку не удалось. Отключайте подозрительные мод-клиенты (оптимизация, миникарты, шейдеры) по одному."),
        ));
    }
}

fn rule_mixin(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if !re!(r"InvalidInjectionException|MixinApplyError|MixinTransformerError|MixinPrepareError|Mixin apply for mod|Mixin transformation of").is_match(text) {
        return;
    }
    let mut ids: Vec<String> = Vec::new();
    for c in re!(r"Mixin apply for mod ([\w.\-]+) failed").captures_iter(text) {
        ids.push(c[1].to_string());
    }
    for c in re!(r"from mod ([\w.\-]+)\]").captures_iter(text) {
        ids.push(c[1].to_string());
    }
    ids.dedup();
    let mut done: Vec<String> = Vec::new();
    for id in ids {
        if done.contains(&id) {
            continue;
        }
        done.push(id.clone());
        if let Some(m) = find_by_id(&ctx.mods, &id) {
            out.push(finding(
                "mixin",
                tf!("Ошибка Mixin в моде «{}»", m.display_name()),
                tr("Мод не смог внедриться в игру — обычно конфликт с другим модом или неподходящая версия."),
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: tr("ошибка Mixin") }],
            ));
        }
    }
}

fn rule_config(text: &str, out: &mut Vec<Finding>) {
    for c in re!(r"Failed loading config file ([\w.\-]+\.toml) of type \w+ for (?:modid )?([\w.\-]+)").captures_iter(text) {
        out.push(finding(
            "bad-config",
            tf!("Повреждён конфиг {}", &c[1]),
            tf!("Мод «{}» не смог прочитать конфиг — переименуем его, мод создаст новый.", &c[2]),
            Confidence::High,
            vec![Action::ResetConfig { file: c[1].to_string() }],
        ));
    }
}

fn rule_corrupt_jar(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        if re!(r"zip END header not found|invalid LOC header|error in opening zip file|Invalid or corrupt jarfile|ZipException").is_match(line) {
            for c in re!(r"([^\\/\s'\x22:]+\.jar)").captures_iter(line) {
                names.push(c[1].to_string());
            }
        }
    }
    names.dedup();
    let mut matched = false;
    for n in names {
        if let Some(m) = ctx.mods.iter().find(|m| m.file_name.trim_end_matches(".disabled") == n) {
            matched = true;
            out.push(finding(
                "corrupt-jar",
                tf!("Повреждён файл {}", m.file_name),
                tr("jar-файл не открывается (недокачан или повреждён). Отключим его — скачайте мод заново."),
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: tr("повреждённый jar") }],
            ));
        }
    }
    if !matched && re!(r"zip END header not found|invalid LOC header|Invalid or corrupt jarfile").is_match(text) {
        out.push(advice("corrupt-jar-unknown", &tr("Повреждён один из jar-файлов"), &tr("Один из файлов недокачан. Перекачайте последние добавленные моды.")));
    }
}

fn rule_gpu_and_native(text: &str, out: &mut Vec<Finding>) {
    if text.contains("GLFW error 65542") || text.contains("does not appear to support OpenGL") || text.contains("Pixel format not accelerated") {
        out.push(advice(
            "opengl",
            &tr("Проблема с видеодрайвером (OpenGL)"),
            &tr("Обновите драйвер видеокарты и запускайте игру на дискретной видеокарте (настройки графики Windows)."),
        ));
    }
    if let Some(c) = re!(r"Problematic frame:\s*\n#\s*C\s+\[([\w.\-]+\.dll)").captures(text) {
        let dll = c[1].to_string();
        if re!(r"(?i)(nvoglv\d+|atio6axx|atioglxx|ig\w*icd\d+|igd\w*umd\d+|amdxx\d+|amdxc\d+|nvwgf2umx)\.dll").is_match(&dll) {
            out.push(advice(
                "gpu-crash",
                &tf!("Падение в драйвере видеокарты ({})", dll),
                &tr("Обновите или переустановите драйвер видеокарты; отключите оверлеи (Steam, Discord, MSI Afterburner)."),
            ));
        } else {
            out.push(advice(
                "native-crash",
                &tf!("Нативное падение JVM в {}", dll),
                &tf!("Крэш произошёл в библиотеке {}. Если это оверлей/хук (Steam, Discord, RTSS, GeForce Experience) — отключите его.", dll),
            ));
        }
    }
}

fn rule_server_misc(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if ctx.side != GameSide::Server {
        return;
    }
    if text.contains("You need to agree to the EULA") {
        out.push(advice("eula", &tr("Не принято EULA"), &tr("Примите лицензионное соглашение Minecraft (EULA) в настройках сервера и запустите снова.")));
    }
    if text.contains("FAILED TO BIND TO PORT") || text.contains("Address already in use") {
        out.push(advice("port-busy", &tr("Порт сервера занят"), &tr("Другой сервер/программа уже использует этот порт. Закройте её или смените server-port в настройках сервера.")));
    }
}

fn version_key(v: &str) -> Vec<u64> {
    re!(r"\d+").find_iter(v).filter_map(|m| m.as_str().parse().ok()).collect()
}

fn static_checks(ctx: &CrashContext, out: &mut Vec<Finding>) {
    // 1. Дубликаты одного мода
    let mut groups: BTreeMap<String, Vec<&ModInfo>> = BTreeMap::new();
    for m in ctx.mods.iter().filter(|m| m.enabled) {
        if let Some(id) = &m.mod_id {
            groups.entry(id.to_lowercase()).or_default().push(m);
        }
    }
    for (id, mut list) in groups {
        if list.len() < 2 {
            continue;
        }
        list.sort_by(|a, b| {
            version_key(a.version.as_deref().unwrap_or("")).cmp(&version_key(b.version.as_deref().unwrap_or("")))
                .then(a.file_name.cmp(&b.file_name))
        });
        let keep = list.pop().unwrap();
        let actions: Vec<Action> = list
            .iter()
            .map(|m| Action::DisableMod { file_name: m.file_name.clone(), why: tf!("дубликат «{}»", id) })
            .collect();
        out.push(finding(
            "duplicate-mod",
            tf!("Мод «{}» установлен несколько раз", id),
            tf!("Оставим {}, остальные отключим.", keep.file_name),
            Confidence::High,
            actions,
        ));
    }
    // 2. Клиентские моды в папке сервера
    if ctx.side == GameSide::Server {
        for m in ctx.mods.iter().filter(|m| m.enabled && m.meta_side == Side::Client) {
            out.push(finding(
                "client-mod-on-server",
                tf!("Клиентский мод на сервере: «{}»", m.display_name()),
                tf!("Мод сам объявляет себя клиентским ({}).", m.side_reason),
                Confidence::High,
                vec![Action::MarkClientOnly { file_name: m.file_name.clone() }],
            ));
        }
    }
}

/// Известные несовместимые пары модов: (названия группы A, группа B, пояснение).
/// Группы сопоставляются по id мода или началу имени файла. Какую сторону отключать, решает `pick_loser`.
const CONFLICTS: &[(&[&str], &[&str], &str)] = &[
    (&["sodium"], &["embeddium", "rubidium"], "Sodium и Embeddium/Rubidium — два варианта одного и того же мода оптимизации графики (Embeddium — порт Sodium для Forge/NeoForge). Вместе они вызывают краш при запуске."),
    (&["embeddium"], &["rubidium"], "Rubidium и Embeddium — старый и новый порт Sodium для Forge, одновременно работать не могут."),
    (&["iris"], &["oculus"], "Iris (Fabric) и Oculus (Forge) — один и тот же мод шейдеров для разных загрузчиков."),
    (&["optifine", "optifabric", "optifine-"], &["sodium", "embeddium", "rubidium", "iris", "oculus"], "OptiFine конфликтует с модами оптимизации графики и шейдеров (Sodium, Embeddium, Rubidium, Iris, Oculus)."),
];

fn mods_matching<'a>(ctx: &'a CrashContext, keys: &[&str]) -> Vec<&'a ModInfo> {
    ctx.mods
        .iter()
        .filter(|m| m.enabled)
        .filter(|m| {
            let id = m.mod_id.as_deref().map(str::to_lowercase).unwrap_or_default();
            let file = m.file_name.to_lowercase();
            keys.iter().any(|k| id == *k || file.starts_with(k) || file.starts_with(&format!("{k}-")))
        })
        .collect()
}

/// Какую сторону отключить: для графических портов остаётся тот, что родной для загрузчика сборки.
fn first_wins(ctx: &CrashContext, a: &[&str]) -> bool {
    let forge_like = matches!(ctx.loader, Loader::Forge | Loader::NeoForge);
    match a[0] {
        "sodium" => !forge_like,   // Fabric/Quilt: оставляем Sodium; Forge: Embeddium
        "iris" => !forge_like,     // Fabric/Quilt: Iris; Forge: Oculus
        "embeddium" => true,       // против Rubidium побеждает Embeddium
        _ => false,                // OptiFine всегда проигрывает
    }
}

/// Сбои до загрузки Forge/Fabric: JVM, модули, нативные библиотеки, повреждённые файлы версии, мод не того загрузчика, коды выхода.
fn rule_early(ctx: &CrashContext, text: &str, exit_code: Option<i32>, out: &mut Vec<Finding>) {
    // Конфликт модулей Java (дубли библиотек в classpath / старый лаунчер)
    if let Some(c) = re!(r"ResolutionException: Module ([\w.\-]+) contains package ([\w.]+)").captures(text) {
        out.push(advice(
            "module-resolution",
            &tf!("Конфликт модулей Java: {} / {}", &c[1], &c[2]),
            &tr("Одна и та же библиотека попала в запуск дважды (обычно ошибка старого лаунчера или дубли модов). Обновите Ferrum до последней версии, удалите дубли модов и перезапустите игру."),
        ));
    } else if re!(r"ResolutionException|FindException: Module ").is_match(text) {
        out.push(advice(
            "module-resolution",
            &tr("Ошибка модулей Java при старте"),
            &tr("Загрузчику не хватает библиотеки или Java не подходит. Проверьте версию Java в настройках сборки и переустановите загрузчик (удалите сборку и создайте заново, если не помогло)."),
        ));
    }
    // Нативные библиотеки LWJGL не найдены
    if re!(r"UnsatisfiedLinkError: no (lwjgl|lwjgl64|jinput|OpenAL\w*) in java\.library\.path|Failed to locate library: lwjgl").is_match(text) {
        out.push(advice(
            "natives-missing",
            &tr("Не найдены нативные библиотеки LWJGL"),
            &tr("Папка natives пуста или не создана. Обновите Ferrum до последней версии и запустите сборку снова — лаунчер докачает и распакует нативные файлы. Антивирус мог удалить .dll — добавьте папку Ferrum в исключения."),
        ));
    }
    if text.contains("Can't load IA 32-bit .dll on a AMD 64-bit platform") || text.contains("Can't load AMD 64-bit .dll on a IA 32-bit platform") {
        out.push(advice(
            "java-bitness",
            &tr("Java не той разрядности"),
            &tr("Установлена 32-битная Java на 64-битной системе (или наоборот). Укажите 64-битную Java в настройках сборки или уберите путь, чтобы лаунчер подобрал её сам."),
        ));
    }
    // Нет главного класса / библиотек загрузчика
    if let Some(c) = re!(r"Could not find or load main class ([\w.$]+)|ClassNotFoundException: ([\w.$]*(?:BootstrapLauncher|KnotClient|LaunchWrapper|MinecraftMain)[\w.$]*)").captures(text) {
        let class = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or("");
        out.push(advice(
            "main-class",
            &tf!("Не найден главный класс запуска ({})", class),
            &tr("Не скачались файлы загрузчика или версии. Запустите сборку снова (лаунчер докачает недостающее); если не помогло — удалите папку versions этой версии и запустите ещё раз."),
        ));
    }
    if re!(r"NoClassDefFoundError: net/minecraft/(client|server)/Main|NoClassDefFoundError: net/minecraft/client/Minecraft\b").is_match(text) && !re!(r"Caused by: java\.lang\.ClassNotFoundException: .*mod").is_match(text) {
        out.push(advice(
            "client-jar",
            &tr("Файл клиента Minecraft повреждён или не соответствует загрузчику"),
            &tr("Удалите файл версии (папка versions → ваша версия) и запустите игру: лаунчер скачает его заново. Проверьте, что версия загрузчика подходит к версии Minecraft."),
        ));
    }
    // Параметры памяти и общая ошибка запуска JVM
    if text.contains("Initial heap size set to a larger value than the maximum heap size") {
        out.push(advice(
            "xms-gt-xmx",
            &tr("Начальный размер памяти больше максимального"),
            &tr("В JVM-аргументах сборки задан -Xms больше -Xmx. Уберите -Xms из аргументов в настройках сборки."),
        ));
    }
    if text.contains("Could not create the Java Virtual Machine") || text.contains("Error occurred during initialization of VM") {
        if !out.iter().any(|f| matches!(f.id, "heap-reserve" | "bad-jvm-arg" | "xms-gt-xmx")) {
            out.push(advice(
                "jvm-init",
                &tr("Java не смогла запуститься"),
                &tr("Проверьте JVM-аргументы и объём памяти в настройках сборки (попробуйте 3–4 ГБ и пустые аргументы), закройте другие тяжёлые программы."),
            ));
        }
    }
    if re!(r"java\.lang\.UnsupportedOperationException: The Security Manager is deprecated|-XX:\+UseConcMarkSweepGC|UseConcMarkSweepGC").is_match(text) && text.contains("Unrecognized") {
        out.push(advice("old-gc-flag", &tr("Устаревший параметр сборщика мусора"), &tr("Уберите -XX:+UseConcMarkSweepGC из JVM-аргументов: на новой Java его нет.")));
    }
    // Диск и права
    if re!(r"(?i)no space left on device|недостаточно места на диске|There is not enough space on the disk").is_match(text) {
        out.push(advice("disk-full", &tr("Закончилось место на диске"), &tr("Освободите место на диске с игрой (нужно несколько ГБ) и запустите снова.")));
    }
    if re!(r"(?i)AccessDeniedException|Отказано в доступе|Access is denied").is_match(text) {
        out.push(advice(
            "access-denied",
            &tr("Нет доступа к файлам"),
            &tr("Антивирус или права Windows блокируют файл. Добавьте папку Ferrum в исключения антивируса и не держите игру в защищённых папках (Program Files)."),
        ));
    }
    if re!(r"(?i)'java(w)?(\.exe)?' is not recognized|Не удаётся найти указанный файл.*java|java\.exe.*(не найден|not found)").is_match(text) {
        out.push(advice("java-missing", &tr("Не найдена Java"), &tr("Путь к Java в настройках неверный. Очистите поле «Путь к Java» — лаунчер скачает подходящую сам.")));
    }
    // Мод не для этого загрузчика (ломает старт ещё до загрузки модов)
    let mut bad: Vec<String> = Vec::new();
    for line in text.lines() {
        if re!(r"(?i)Invalid mod file found|InvalidModFileException|Missing or invalid mods\.toml|has no mods\.toml|is not a valid mod file|Failed to load mod file|ModFileLoadingException").is_match(line) && !line.contains("fmlcore") && !line.contains("javafmllanguage") && !line.contains("lowcodelanguage") && !line.contains("mclanguage") {
            for c in re!(r"([^\\/\s'\x22:]+\.jar)").captures_iter(line) {
                bad.push(c[1].to_string());
            }
        }
    }
    bad.sort();
    bad.dedup();
    for n in bad {
        if let Some(m) = ctx.mods.iter().find(|m| m.enabled && m.file_name == n) {
            out.push(finding(
                "wrong-loader-mod",
                tf!("Мод «{}» не подходит к этому загрузчику", m.display_name()),
                tr("Загрузчик не смог прочитать файл мода (мод для другого загрузчика или повреждён). Отключим его."),
                Confidence::High,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: tr("мод не подходит к загрузчику") }],
            ));
        }
    }
    // Дубли модов
    if re!(r"(?i)duplicate mod|found duplicate mods|Mod .* is duplicated|DuplicateModsFoundException").is_match(text) {
        out.push(advice("duplicate-mods", &tr("В папке mods лежат дубли одного мода"), &tr("Оставьте в списке модов только одну версию каждого мода (лишние отключите или удалите).")));
    }
    // Нет вывода, только код выхода
    if out.is_empty() {
        if let Some(code) = exit_code.filter(|c| *c != 0) {
            let (id, title, text_) = match code as u32 {
                0xC0000005 => ("exit-av", tr("Игра упала с нарушением доступа к памяти (0xC0000005)"), tr("Чаще всего виноват драйвер видеокарты, оверлей (Steam, Discord, MSI Afterburner) или нехватка памяти. Обновите драйвер и отключите оверлеи.")),
                0xC0000409 => ("exit-stack", tr("Игра упала (0xC0000409)"), tr("Обычно это драйвер видеокарты или оверлей. Обновите драйвер, отключите оверлеи и запустите на дискретной видеокарте.")),
                0xC0000142 | 0xC0000135 => ("exit-dll", tr("Не загрузилась системная библиотека"), tr("Установите актуальные пакеты Microsoft Visual C++ (x64) и перезапустите компьютер.")),
                0xC000013A | 0xC0000008 => ("exit-killed", tr("Игру закрыли извне"), tr("Процесс завершили вручную или закрылась консоль. Запустите игру через лаунчер и не закрывайте его.")),
                137 | 0xCFFFFFFF | 0xFFFFFFFF => ("exit-oom-kill", tr("Системе не хватило памяти — процесс убит"), tr("Уменьшите память для игры (3–4 ГБ при 8 ГБ ОЗУ) и закройте браузер и другие программы.")),
                1 => ("exit-1", tr("Игра закрылась с ошибкой без подробностей"), tr("Лог пустой — игра упала до старта загрузчика. Проверьте: версию Java (для 1.16 и старше нужна Java 8, для 1.17+ — 17/21), память, JVM-аргументы и недавно добавленные моды. Включите «Сохранить в файл» в логе игры и пришлите файл.")),
                _ => ("exit-code", tf!("Игра завершилась с кодом {}", code), tr("В логе нет понятной причины. Проверьте Java, память, JVM-аргументы и недавно добавленные моды.")),
            };
            out.push(advice(id, &title, &text_));
        }
    }
}

fn rule_known_conflicts(ctx: &CrashContext, out: &mut Vec<Finding>) {
    for (a, b, note) in CONFLICTS {
        let (ma, mb) = (mods_matching(ctx, a), mods_matching(ctx, b));
        if ma.is_empty() || mb.is_empty() {
            continue;
        }
        let (keep, drop) = if first_wins(ctx, a) { (&ma, &mb) } else { (&mb, &ma) };
        // OptiFine — всегда отключаем его сторону, а не графические моды
        let (keep, drop) = if a[0] == "optifine" { (&mb, &ma) } else { (keep, drop) };
        let names = |v: &Vec<&ModInfo>| v.iter().map(|m| m.display_name()).collect::<Vec<_>>().join(", ");
        out.push(finding(
            "known-conflict",
            tf!("Несовместимые моды: {} и {}", names(&ma), names(&mb)),
            format!("{} {}", tr(note), tf!("Оставим: {}; отключим: {}.", names(keep), names(drop))),
            Confidence::High,
            drop.iter()
                .map(|m| Action::DisableMod { file_name: m.file_name.clone(), why: tr("несовместим с другим установленным модом") })
                .collect(),
        ));
    }
}

fn dedupe_findings(v: Vec<Finding>) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for f in v {
        if out.iter().any(|o| o.id == f.id && o.title == f.title) {
            continue;
        }
        out.push(f);
    }
    out
}

pub fn analyze(ctx: &CrashContext, input: &CrashInput) -> RepairPlan {
    let mut text = String::new();
    if let Some(c) = &input.crash_report {
        text.push_str(c);
        text.push('\n');
    }
    text.push_str(&input.log);
    if let Some(h) = &input.hs_err {
        text.push('\n');
        text.push_str(h);
    }

    let mut out: Vec<Finding> = Vec::new();
    rule_java(ctx, &text, &mut out);
    rule_memory(ctx, &text, &mut out);
    rule_fabric_deps(ctx, &text, &mut out);
    rule_forge_deps(ctx, &text, &mut out);
    rule_legacy_missing(ctx, &text, &mut out);
    rule_server_client_class(ctx, &text, &mut out);
    rule_mixin(ctx, &text, &mut out);
    rule_config(&text, &mut out);
    rule_corrupt_jar(ctx, &text, &mut out);
    rule_gpu_and_native(&text, &mut out);
    rule_early(ctx, &text, input.exit_code, &mut out);
    rule_server_misc(ctx, &text, &mut out);
    static_checks(ctx, &mut out);
    rule_known_conflicts(ctx, &mut out);

    if out.is_empty() {
        let s = suspects(&text, &ctx.mods);
        if let Some((m, n)) = s.first() {
            out.push(finding(
                "suspect",
                tf!("Вероятный виновник: «{}»", m.display_name()),
                tf!("Мод встречается в стеке ошибки ({} раз). Это догадка — отключите мод и проверьте запуск.", n),
                Confidence::Low,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: tr("вероятный виновник краша") }],
            ));
        } else if input.exit_code.map(|c| c != 0).unwrap_or(false) || !text.trim().is_empty() {
            out.push(advice(
                "unknown",
                &tr("Причину определить не удалось"),
                &tr("Автоматических совпадений нет. Откройте последний crash-report / latest.log: нужная строка обычно после «Caused by:»."),
            ));
        }
    }
    RepairPlan { findings: dedupe_findings(out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loaders::Loader;
    use std::path::Path;

    fn mk(file: &str, id: &str, ver: &str, pkgs: &[&str]) -> ModInfo {
        let mut m = ModInfo::empty(Path::new(file));
        m.mod_id = Some(id.into());
        m.version = Some(ver.into());
        m.packages = pkgs.iter().map(|s| s.to_string()).collect();
        m
    }

    fn ctx(side: GameSide, mods: Vec<ModInfo>) -> CrashContext {
        CrashContext {
            side,
            mc_version: "1.20.1".into(),
            loader: Loader::Fabric,
            java_major: Some(17),
            required_java: Some(17),
            memory_mb: 2048,
            max_memory_mb: 8192,
            mods,
        }
    }

    fn input(log: &str) -> CrashInput {
        CrashInput { log: log.into(), ..Default::default() }
    }

    fn has(plan: &RepairPlan, a: &Action) -> bool {
        plan.all_actions().contains(a)
    }

    #[test]
    fn fabric_missing_dependencies() {
        let log = "net.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other!\n\
A potential solution has been determined, this may resolve your problem:\n\
\t - Install fabric-api, version 0.92.2+1.20.1 or later.\n\
\t - Install cloth-config, any version.\n\
More details:\n\
\t - Mod 'Mod Menu' (modmenu) 7.2.2 requires version 0.92 or later of fabric-api, which is missing!\n";
        let plan = analyze(&ctx(GameSide::Client, vec![mk("modmenu.jar", "modmenu", "7", &[])]), &input(log));
        assert!(has(&plan, &Action::InstallDependency { mod_id: "fabric-api".into(), required_by: Some("modmenu".into()) }));
        assert!(has(&plan, &Action::InstallDependency { mod_id: "cloth-config".into(), required_by: None }));
        assert!(plan.auto_actions().len() >= 2);
    }

    #[test]
    fn forge_missing_and_legacy() {
        let log = "Mod ID: 'jei', Requested by: 'xyz', Expected range: '[15.0.0,)', Actual version: '[MISSING]'\n\
Mod ID: 'minecraft', Requested by: 'oldmod', Expected range: '[1.19.2]', Actual version: '1.20.1'\n";
        let c = ctx(GameSide::Client, vec![mk("oldmod-1.0.jar", "oldmod", "1.0", &[])]);
        let plan = analyze(&c, &input(log));
        assert!(has(&plan, &Action::InstallDependency { mod_id: "jei".into(), required_by: Some("xyz".into()) }));
        assert!(has(&plan, &Action::DisableMod { file_name: "oldmod-1.0.jar".into(), why: "требует minecraft [1.19.2]".into() }));
        // wrong-core — не автоматическое
        assert!(!plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { .. })));

        let legacy = "cpw.mods.fml.common.MissingModsException: Mod Angelica (angelica) requires [gtnhlib@[0.2.0,)]\n";
        let plan = analyze(&c, &input(legacy));
        assert!(has(&plan, &Action::InstallDependency { mod_id: "gtnhlib".into(), required_by: Some("angelica".into()) }));
    }

    #[test]
    fn java_and_memory() {
        let log = "java.lang.UnsupportedClassVersionError: net/minecraft/client/main/Main has been compiled by a more recent version of the Java Runtime (class file version 65.0), this version of the Java Runtime only recognizes class file versions up to 52.0";
        let mut c = ctx(GameSide::Client, vec![]);
        c.java_major = Some(8);
        assert!(has(&analyze(&c, &input(log)), &Action::UseJava { major: 21 }));

        let plan = analyze(&c, &input("Exception in thread \"main\" java.lang.OutOfMemoryError: Java heap space"));
        assert!(has(&plan, &Action::SetMemory { mb: 3072 }));
        c.memory_mb = 8192;
        let plan = analyze(&c, &input("java.lang.OutOfMemoryError: Java heap space"));
        assert!(plan.all_actions().is_empty() && !plan.advice().is_empty());

        let plan = analyze(&c, &input("Unrecognized VM option 'UseConcMarkSweepGC'"));
        assert!(has(&plan, &Action::RemoveJvmArg { arg: "UseConcMarkSweepGC".into() }));

        let legacy = "java.lang.ClassCastException: class jdk.internal.loader.ClassLoaders$AppClassLoader cannot be cast to class java.net.URLClassLoader";
        assert!(has(&analyze(&c, &input(legacy)), &Action::UseJava { major: 8 }));
    }

    #[test]
    fn client_mod_on_server_found_by_stack() {
        let log = "java.lang.RuntimeException: Attempted to load class net/minecraft/client/gui/screens/Screen for invalid dist DEDICATED_SERVER\n\
\tat net.minecraftforge.fml.loading.RuntimeDistCleaner.processClassWithFlags(RuntimeDistCleaner.java:56)\n\
\tat com.coolmod.client.Gui.<clinit>(Gui.java:12)\n\
\tat com.coolmod.Main.init(Main.java:30)\n";
        let mods = vec![
            mk("coolmod.jar", "coolmod", "1", &["com/coolmod"]),
            mk("other.jar", "other", "1", &["org/other"]),
        ];
        let plan = analyze(&ctx(GameSide::Server, mods), &input(log));
        assert!(has(&plan, &Action::MarkClientOnly { file_name: "coolmod.jar".into() }));
        assert!(plan.auto_actions().contains(&Action::MarkClientOnly { file_name: "coolmod.jar".into() }));
    }

    #[test]
    fn mixin_config_and_duplicates() {
        let mods = vec![mk("cool-1.0.jar", "coolmod", "1.0", &[]), mk("cool-1.2.jar", "coolmod", "1.2", &[])];
        let log = "Mixin apply for mod coolmod failed coolmod.mixins.json:FooMixin from mod coolmod -> net.minecraft.X: org.spongepowered.asm.mixin.injection.throwables.InvalidInjectionException\n\
Failed loading config file coolmod-common.toml of type COMMON for modid coolmod";
        let plan = analyze(&ctx(GameSide::Client, mods), &input(log));
        assert!(plan.findings.iter().any(|f| f.id == "mixin" && f.confidence == Confidence::Medium));
        assert!(has(&plan, &Action::ResetConfig { file: "coolmod-common.toml".into() }));
        // дубликат: оставляем новую версию, старую отключаем
        assert!(plan.auto_actions().contains(&Action::DisableMod { file_name: "cool-1.0.jar".into(), why: "дубликат «coolmod»".into() }));
        assert!(!plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name == "cool-1.2.jar")));
    }

    #[test]
    fn unknown_log_gives_advice_and_hs_err_gpu() {
        let plan = analyze(&ctx(GameSide::Client, vec![]), &input("something odd happened"));
        assert_eq!(plan.findings[0].id, "unknown");
        let mut inp = input("");
        inp.hs_err = Some("# Problematic frame:\n# C  [ig9icd64.dll+0x123]\n".into());
        let plan = analyze(&ctx(GameSide::Client, vec![]), &inp);
        assert!(plan.findings.iter().any(|f| f.id == "gpu-crash"));
    }

    #[test]
    fn known_conflicts_sodium_embeddium() {
        let mods = vec![mk("sodium-fabric-0.5.jar", "sodium", "0.5", &[]), mk("embeddium-0.3.jar", "embeddium", "0.3", &[]), mk("optifine_HD_U.jar", "optifine", "1", &[])];
        let plan = analyze(&ctx(GameSide::Client, mods.clone()), &input("Mixin apply failed"));
        assert!(plan.findings.iter().any(|f| f.id == "known-conflict"));
        // Fabric: оставляем Sodium, отключаем Embeddium и OptiFine
        assert!(plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name == "embeddium-0.3.jar")));
        assert!(plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name == "optifine_HD_U.jar")));
        assert!(!plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name.starts_with("sodium"))));
        // Forge: наоборот
        let mut c = ctx(GameSide::Client, mods);
        c.loader = Loader::Forge;
        let plan = analyze(&c, &input(""));
        assert!(plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name.starts_with("sodium"))));
        assert!(!plan.auto_actions().iter().any(|a| matches!(a, Action::DisableMod { file_name, .. } if file_name == "embeddium-0.3.jar")));
    }

    #[test]
    fn early_failures_are_recognized() {
        let c = ctx(GameSide::Client, vec![]);
        let p = analyze(&c, &input("Exception in thread \"main\" java.lang.module.ResolutionException: Module minecraft contains package net.minecraft.server, module _1._20._1 exports package net.minecraft.server to minecraft"));
        assert!(p.findings.iter().any(|f| f.id == "module-resolution"));
        let p = analyze(&c, &input("Caused by: java.lang.UnsatisfiedLinkError: no lwjgl in java.library.path"));
        assert!(p.findings.iter().any(|f| f.id == "natives-missing"));
        let p = analyze(&c, &input("Error occurred during initialization of VM\nInitial heap size set to a larger value than the maximum heap size"));
        assert!(p.findings.iter().any(|f| f.id == "xms-gt-xmx"));
        let mut i = input("");
        i.exit_code = Some(0xC0000409u32 as i32);
        assert!(analyze(&c, &i).findings.iter().any(|f| f.id == "exit-stack"));
        let m = mk("bad-mod.jar", "bad", "1", &[]);
        let c2 = ctx(GameSide::Client, vec![m]);
        let p = analyze(&c2, &input("net.minecraftforge.fml.loading.moddiscovery.InvalidModFileException: Invalid mod file found C:\\mods\\bad-mod.jar: Missing mods.toml"));
        assert!(p.findings.iter().any(|f| f.id == "wrong-loader-mod"));
    }
}
