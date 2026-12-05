use super::*;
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
                        format!("Нужна Java {need} или новее"),
                        format!("Игра или мод скомпилированы под Java {need}, а запущено на более старой."),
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
            format!("Эта сборка не работает на такой новой Java — нужна Java {req}"),
            "Загрузчик/мод не понимает байткод новой Java.",
            Confidence::High,
            vec![Action::UseJava { major: req }],
        ));
    }
    if text.contains("cannot be cast to") && text.contains("URLClassLoader") && text.contains("jdk.internal.loader") {
        out.push(finding(
            "java-9-legacy",
            "Старый Forge не запускается на Java 9+",
            "Для Minecraft ≤ 1.12.2 нужна именно Java 8.",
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
                "Не хватает оперативной памяти",
                format!("Выделено {} МБ — увеличим до {} МБ.", ctx.memory_mb, target),
                Confidence::High,
                vec![Action::SetMemory { mb: target }],
            ));
        } else {
            out.push(advice(
                "oom-max",
                "Не хватает памяти, а выделено уже максимум",
                "Закройте другие программы, уменьшите дальность прорисовки или количество модов — выделить больше памяти нельзя.",
            ));
        }
    }
    if text.contains("Could not reserve enough space") || text.contains("Invalid maximum heap size") {
        let target = (ctx.memory_mb / 2 / 512 * 512).max(1024);
        out.push(finding(
            "heap-reserve",
            "Нельзя выделить столько памяти",
            format!("Система не смогла выделить {} МБ — снизим до {} МБ.", ctx.memory_mb, target),
            Confidence::High,
            vec![Action::SetMemory { mb: target }],
        ));
    }
    if let Some(c) = re!(r"Unrecognized VM option '([^']+)'").captures(text) {
        let opt = c[1].trim_start_matches(['+', '-']).to_string();
        out.push(finding(
            "bad-jvm-arg",
            format!("Неизвестный параметр JVM «{opt}»"),
            "Параметр не поддерживается этой версией Java — уберём его из аргументов запуска.",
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
            format!("Не хватает мода-зависимости: {dep}"),
            match &by {
                Some(b) => format!("Мод «{b}» требует «{dep}», но он не установлен."),
                None => format!("Загрузчик сообщает, что нужно установить «{dep}»."),
            },
            Confidence::High,
            vec![Action::InstallDependency { mod_id: dep, required_by: by }],
        ));
    }
    for c in re!(r"\(([\w.\-]+)\)[^\n]*?requires[^\n]*?\bminecraft\b[^\n]*?wrong version is present").captures_iter(text) {
        if let Some(m) = find_by_id(&ctx.mods, &c[1]) {
            out.push(finding(
                "wrong-mc",
                format!("Мод «{}» не подходит для Minecraft {}", m.display_name(), ctx.mc_version),
                "Мод собран под другую версию игры.",
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: "версия Minecraft не подходит".into() }],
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
                    format!("Не хватает мода-зависимости: {dep}"),
                    format!("Мод «{by}» требует «{dep}» {range}, но он не установлен."),
                    Confidence::High,
                    vec![Action::InstallDependency { mod_id: dep, required_by: Some(by) }],
                ));
            }
        } else if is_core {
            let mut actions = vec![];
            if let Some(m) = find_by_id(&ctx.mods, &by) {
                actions.push(Action::DisableMod { file_name: m.file_name.clone(), why: format!("требует {dep} {range}") });
            }
            out.push(finding(
                "wrong-core",
                format!("Мод «{by}» не подходит: нужен {dep} {range}, а стоит {actual}"),
                "Версия мода не совпадает с версией игры/загрузчика.",
                Confidence::Medium,
                actions,
            ));
        } else {
            out.push(advice(
                "dep-version",
                &format!("Неподходящая версия «{dep}»"),
                &format!("Мод «{by}» требует «{dep}» {range}, установлено {actual}. Обновите или замените «{dep}»."),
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
            format!("Не хватает мода-зависимости: {dep}"),
            format!("Мод «{by}» требует «{dep}», но он не установлен."),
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
                    "Нужна другая версия Forge",
                    &format!("Мод «{by}» требует {dep} другой версии — поставьте подходящий Forge."),
                ));
            } else if !installed(ctx, &dep) {
                out.push(finding(
                    "missing-dep",
                    format!("Не хватает мода-зависимости: {dep}"),
                    format!("Мод «{by}» требует «{dep}», но он не установлен."),
                    Confidence::High,
                    vec![Action::InstallDependency { mod_id: dep, required_by: Some(by.clone()) }],
                ));
            }
        }
    }
    if !found && text.contains("MissingModsException") {
        out.push(advice(
            "missing-mods",
            "Не хватает модов-зависимостей",
            "Forge сообщает об отсутствующих модах — посмотрите строку MissingModsException в логе и установите перечисленные моды.",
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
            format!("Клиентский мод на сервере: «{}»", top.display_name()),
            "Мод использует классы клиента Minecraft, которых нет на сервере. Уберём его с сервера и запомним, что он клиентский.",
            if clear { Confidence::High } else { Confidence::Medium },
            vec![Action::MarkClientOnly { file_name: top.file_name.clone() }],
        ));
    } else {
        out.push(advice(
            "client-mod-unknown",
            "На сервере есть клиентский мод",
            "В логе видно обращение к клиентским классам, но найти мод по стеку не удалось. Отключайте подозрительные мод-клиенты (оптимизация, миникарты, шейдеры) по одному.",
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
                format!("Ошибка Mixin в моде «{}»", m.display_name()),
                "Мод не смог внедриться в игру — обычно конфликт с другим модом или неподходящая версия.",
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: "ошибка Mixin".into() }],
            ));
        }
    }
}

fn rule_config(text: &str, out: &mut Vec<Finding>) {
    for c in re!(r"Failed loading config file ([\w.\-]+\.toml) of type \w+ for (?:modid )?([\w.\-]+)").captures_iter(text) {
        out.push(finding(
            "bad-config",
            format!("Повреждён конфиг {}", &c[1]),
            format!("Мод «{}» не смог прочитать конфиг — переименуем его, мод создаст новый.", &c[2]),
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
                format!("Повреждён файл {}", m.file_name),
                "jar-файл не открывается (недокачан или повреждён). Отключим его — скачайте мод заново.",
                Confidence::Medium,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: "повреждённый jar".into() }],
            ));
        }
    }
    if !matched && re!(r"zip END header not found|invalid LOC header|Invalid or corrupt jarfile").is_match(text) {
        out.push(advice("corrupt-jar-unknown", "Повреждён один из jar-файлов", "Один из файлов недокачан. Перекачайте последние добавленные моды."));
    }
}

fn rule_gpu_and_native(text: &str, out: &mut Vec<Finding>) {
    if text.contains("GLFW error 65542") || text.contains("does not appear to support OpenGL") || text.contains("Pixel format not accelerated") {
        out.push(advice(
            "opengl",
            "Проблема с видеодрайвером (OpenGL)",
            "Обновите драйвер видеокарты и запускайте игру на дискретной видеокарте (настройки графики Windows).",
        ));
    }
    if let Some(c) = re!(r"Problematic frame:\s*\n#\s*C\s+\[([\w.\-]+\.dll)").captures(text) {
        let dll = c[1].to_string();
        if re!(r"(?i)(nvoglv\d+|atio6axx|atioglxx|ig\w*icd\d+|igd\w*umd\d+|amdxx\d+|amdxc\d+|nvwgf2umx)\.dll").is_match(&dll) {
            out.push(advice(
                "gpu-crash",
                &format!("Падение в драйвере видеокарты ({dll})"),
                "Обновите или переустановите драйвер видеокарты; отключите оверлеи (Steam, Discord, MSI Afterburner).",
            ));
        } else {
            out.push(advice(
                "native-crash",
                &format!("Нативное падение JVM в {dll}"),
                &format!("Крэш произошёл в библиотеке {dll}. Если это оверлей/хук (Steam, Discord, RTSS, GeForce Experience) — отключите его."),
            ));
        }
    }
}

fn rule_server_misc(ctx: &CrashContext, text: &str, out: &mut Vec<Finding>) {
    if ctx.side != GameSide::Server {
        return;
    }
    if text.contains("You need to agree to the EULA") {
        out.push(advice("eula", "Не принято EULA", "Примите лицензионное соглашение Minecraft (EULA) в настройках сервера и запустите снова."));
    }
    if text.contains("FAILED TO BIND TO PORT") || text.contains("Address already in use") {
        out.push(advice("port-busy", "Порт сервера занят", "Другой сервер/программа уже использует этот порт. Закройте её или смените server-port в настройках сервера."));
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
            .map(|m| Action::DisableMod { file_name: m.file_name.clone(), why: format!("дубликат «{id}»") })
            .collect();
        out.push(finding(
            "duplicate-mod",
            format!("Мод «{id}» установлен несколько раз"),
            format!("Оставим {}, остальные отключим.", keep.file_name),
            Confidence::High,
            actions,
        ));
    }
    // 2. Клиентские моды в папке сервера
    if ctx.side == GameSide::Server {
        for m in ctx.mods.iter().filter(|m| m.enabled && m.meta_side == Side::Client) {
            out.push(finding(
                "client-mod-on-server",
                format!("Клиентский мод на сервере: «{}»", m.display_name()),
                format!("Мод сам объявляет себя клиентским ({}).", m.side_reason),
                Confidence::High,
                vec![Action::MarkClientOnly { file_name: m.file_name.clone() }],
            ));
        }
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
    rule_server_misc(ctx, &text, &mut out);
    static_checks(ctx, &mut out);

    if out.is_empty() {
        let s = suspects(&text, &ctx.mods);
        if let Some((m, n)) = s.first() {
            out.push(finding(
                "suspect",
                format!("Вероятный виновник: «{}»", m.display_name()),
                format!("Мод встречается в стеке ошибки ({n} раз). Это догадка — отключите мод и проверьте запуск."),
                Confidence::Low,
                vec![Action::DisableMod { file_name: m.file_name.clone(), why: "вероятный виновник краша".into() }],
            ));
        } else if input.exit_code.map(|c| c != 0).unwrap_or(false) || !text.trim().is_empty() {
            out.push(advice(
                "unknown",
                "Причину определить не удалось",
                "Автоматических совпадений нет. Откройте последний crash-report / latest.log: нужная строка обычно после «Caused by:».",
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
}
