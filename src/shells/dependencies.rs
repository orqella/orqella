//! Early diagnostics for literal local dependencies in the static output.
//! The signed inventory, not this best-effort check, defines the file set.
use super::package::{Files, asset_name};
use anyhow::{Result, bail};

pub(super) fn check(files: &Files) -> Result<()> {
    for (source, bytes) in files {
        let Some((_, extension)) = source.rsplit_once('.') else {
            continue;
        };
        let css = extension.eq_ignore_ascii_case("css");
        if !css && !extension.eq_ignore_ascii_case("js") && !extension.eq_ignore_ascii_case("mjs") {
            continue;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        let mut rest = text;
        let mut previous = "";
        let mut call = "";
        while !rest.is_empty() {
            rest = rest.trim_start();
            let Some(first) = rest.chars().next() else {
                break;
            };
            if let Some(comment) = rest.strip_prefix("/*") {
                rest = comment.split_once("*/").map_or("", |(_, tail)| tail);
                continue;
            }
            if !css && let Some(comment) = rest.strip_prefix("//") {
                rest = comment.split_once('\n').map_or("", |(_, tail)| tail);
                continue;
            }
            if matches!(first, '"' | '\'' | '`') {
                let (literal, tail) = string(&rest[1..], first);
                rest = tail;
                if let Some(value) = literal {
                    let after = tail.trim_start();
                    let dependency = if css {
                        previous.eq_ignore_ascii_case("@import")
                            || (previous == "(" && call.eq_ignore_ascii_case("url"))
                    } else {
                        matches!(previous, "import" | "from")
                            || (previous == "("
                                && match call {
                                    "import" => after.starts_with([')', ',']),
                                    "URL" => after.strip_prefix(',').is_some_and(|arg| {
                                        arg.trim_start().starts_with("import.meta.url")
                                    }),
                                    _ => false,
                                })
                    };
                    if dependency {
                        resolve(files, source, value, css)?;
                    }
                }
                previous = "";
                continue;
            }
            if css && first == '(' && previous.eq_ignore_ascii_case("url") {
                let arg = rest[1..].trim_start();
                if !arg.starts_with(['"', '\'']) {
                    let Some((value, tail)) = arg.split_once(')') else {
                        break;
                    };
                    if !value.contains(['(', '\\']) {
                        resolve(files, source, value.trim(), true)?;
                    }
                    rest = tail;
                    previous = "";
                    continue;
                }
            }
            let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '@' | '-');
            let len = if word(first) {
                rest.find(|c| !word(c)).unwrap_or(rest.len())
            } else {
                first.len_utf8()
            };
            call = previous;
            (previous, rest) = rest.split_at(len);
        }
    }
    Ok(())
}

fn string(mut rest: &str, quote: char) -> (Option<&str>, &str) {
    let mut escaped = false;
    while let Some(i) = rest.find([quote, '\\']) {
        let (value, tail) = rest.split_at(i);
        if tail.starts_with(quote) {
            let literal = !(escaped || quote == '`' && value.contains("${"));
            return (literal.then_some(value), &tail[1..]);
        }
        escaped = true;
        let mut chars = tail[1..].chars();
        chars.next();
        rest = chars.as_str();
    }
    (None, "")
}

fn resolve(files: &Files, source: &str, url: &str, css: bool) -> Result<()> {
    let raw = url.split(['?', '#']).next().unwrap_or("");
    if let Some(path) = raw.strip_prefix("/assets/") {
        if !crate::theme::platform_path(path) {
            bail!("{source}: use a relative snapshot URL instead of a root /assets/ dependency");
        }
        return Ok(());
    }
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains(':')
        || (!css && !raw.starts_with("./") && !raw.starts_with("../"))
    {
        return Ok(());
    }
    if raw.len() > 2048 {
        bail!("{source}: dependency path too long");
    }
    let mut parts: Vec<_> = source.split('/').collect();
    parts.pop();
    for part in raw.split('/') {
        match part {
            "." => (),
            ".." if parts.pop().is_none() => bail!("{source}: dependency leaves the snapshot"),
            ".." => (),
            _ => parts.push(part),
        }
    }
    let name = asset_name(&parts.join("/"))?;
    if !files.contains_key(&name) {
        bail!("{source}: missing shell dependency {name}");
    }
    Ok(())
}
