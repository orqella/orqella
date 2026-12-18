//! One memory-only cookie store per installation, never a shared HTTP client jar.
use super::*;

struct Entry {
    name: String,
    path: String,
    pair: String,
    expires: u64,
}

#[derive(Clone, Default)]
pub(super) struct Jar(Arc<Mutex<Vec<Entry>>>);

impl Jar {
    pub(super) fn seed(&self, cookies: Vec<String>) -> Option<()> {
        for pair in cookies {
            if pair.contains(';') {
                return None;
            }
            self.set("/", &pair)?;
        }
        Some(())
    }

    fn set(&self, path: &str, value: &str) -> Option<()> {
        if value.len() > 4096 || !value.is_ascii() {
            return None;
        }
        let c = cookie::Cookie::parse(value).ok()?;
        let name = c.name();
        if c.domain().is_some()
            || name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"=;,\"".contains(&b))
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "orqella_session"
                    | "orqella_app_access"
                    | "__host-orqella_home"
                    | "oq_home"
                    | "orqella_proxy"
            )
        {
            return None;
        }
        let path = c.path().filter(|p| p.starts_with('/')).unwrap_or_else(|| {
            path.rsplit_once('/')
                .map(|(s, _)| s)
                .filter(|p| !p.is_empty())
                .unwrap_or("/")
        });
        let expires = if let Some(age) = c.max_age() {
            now().saturating_add(age.whole_seconds().max(0) as u64)
        } else {
            c.expires_datetime()
                .map_or(u64::MAX, |v| v.unix_timestamp().max(0) as u64)
        };
        let mut jar = self.0.lock().expect("app cookies");
        jar.retain(|v| v.expires > now() && (v.name != name || v.path != path));
        if expires > now() && jar.len() < 128 {
            jar.push(Entry {
                name: name.to_owned(),
                path: path.to_owned(),
                pair: format!("{}={}", name, c.value()),
                expires,
            });
            jar.sort_by_key(|v| std::cmp::Reverse(v.path.len()));
        }
        Some(())
    }

    pub(super) fn apply(&self, path: &str, h: &mut HeaderMap) {
        let jar = self.0.lock().expect("app cookies");
        let pairs = jar
            .iter()
            .filter(|v| {
                v.expires > now()
                    && path.strip_prefix(&v.path).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with('/') || v.path.ends_with('/')
                    })
            })
            .map(|v| v.pair.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        if !pairs.is_empty()
            && let Ok(value) = pairs.parse()
        {
            h.insert(header::COOKIE, value);
        }
    }
    pub(super) fn update(&self, path: &str, h: &HeaderMap) {
        for v in h.get_all(header::SET_COOKIE) {
            if let Ok(s) = v.to_str() {
                self.set(path, s);
            }
        }
    }
}

#[test]
fn scoped_rotation_and_deletion() {
    let jar = Jar::default();
    jar.seed(vec!["a=1".into()]).unwrap();
    jar.set("/private/start", "b=2; HttpOnly; Secure").unwrap();
    assert!(jar.set("/", "c=3; Domain=example.org").is_none());
    assert!(jar.set("/", "orqella_session=bad").is_none());
    let mut h = HeaderMap::new();
    jar.apply("/private/page", &mut h);
    assert_eq!(h[header::COOKIE], "b=2; a=1");
    jar.set("/", "a=3; Path=/").unwrap();
    jar.apply("/private2", &mut h);
    assert_eq!(h[header::COOKIE], "a=3");
    jar.set("/", "a=; Max-Age=0").unwrap();
    h.clear();
    jar.apply("/", &mut h);
    assert!(h.is_empty());
}
