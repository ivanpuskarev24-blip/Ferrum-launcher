//! Читаемый вид лога игры: старые версии (1.7–1.11) печатают лог в консоль как XML log4j
//! (`<log4j:Event …><log4j:Message><![CDATA[…]]>`). Здесь строки превращаются в обычные `[INFO] текст`.

#[derive(Default)]
pub struct LogCleaner {
    prefix: String,
    in_cdata: bool,
}

fn attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let i = line.find(&key)? + key.len();
    let rest = &line[i..];
    Some(&rest[..rest.find('"')?])
}

impl LogCleaner {
    /// Возвращает строку для показа или `None`, если строка — служебная обёртка XML.
    pub fn feed(&mut self, line: &str) -> Option<String> {
        if self.in_cdata {
            return match line.find("]]>") {
                Some(i) => {
                    self.in_cdata = false;
                    let t = &line[..i];
                    if t.trim().is_empty() { None } else { Some(t.to_string()) }
                }
                None => Some(line.to_string()),
            };
        }
        let t = line.trim_start();
        if t.starts_with("<log4j:Event ") {
            let level = attr(t, "level").unwrap_or("INFO");
            self.prefix = match attr(t, "logger") {
                Some(l) if !l.is_empty() && l != "STDOUT" && l != "STDERR" => format!("[{l}/{level}] "),
                _ => format!("[{level}] "),
            };
            return None;
        }
        if let Some(i) = line.find("<![CDATA[") {
            let rest = &line[i + 9..];
            let is_msg = line[..i].contains("log4j:Message");
            let prefix = if is_msg { self.prefix.clone() } else { String::new() };
            return match rest.find("]]>") {
                Some(j) => Some(format!("{prefix}{}", &rest[..j])),
                None => {
                    self.in_cdata = true;
                    Some(format!("{prefix}{rest}"))
                }
            };
        }
        if t.starts_with("</log4j:") || t.starts_with("<log4j:") {
            return None;
        }
        Some(line.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_log4j_xml() {
        let mut c = LogCleaner::default();
        let input = [
            "<log4j:Event logger=\"FML\" timestamp=\"1\" level=\"WARN\" thread=\"main\">",
            "    <log4j:Message><![CDATA[The coremod does not have a MCVersion]]></log4j:Message>",
            "  </log4j:Event>",
            "  <log4j:Event logger=\"STDERR\" timestamp=\"2\" level=\"ERROR\" thread=\"main\">",
            "    <log4j:Message><![CDATA[Caused by: java.lang.NoSuchMethodError: x",
            "    at a.b.C(C.java:1)",
            "]]></log4j:Message>",
            "  </log4j:Event>",
            "plain line",
        ];
        let out: Vec<String> = input.iter().filter_map(|l| c.feed(l)).collect();
        assert_eq!(out, vec!["[FML/WARN] The coremod does not have a MCVersion", "[ERROR] Caused by: java.lang.NoSuchMethodError: x", "    at a.b.C(C.java:1)", "plain line"]);
    }
}
