use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};

const PAGE: &str = include_str!("../assets/search.html");
const END_OF_HEAD: &str = "</head>";
const MAX_HOST_NAME_BYTES: usize = 253;

#[derive(Debug)]
pub struct SearchPage {
    body: String,
    policy_without_hosts: String,
}

impl SearchPage {
    pub const HEADERS: [(&str, &str); 5] = [
        ("Content-Type", "text/html; charset=utf-8"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
        ("Cache-Control", "private, max-age=300"),
    ];

    pub fn new(icon_path: Option<&str>) -> Self {
        let scripts = hash_sources(PAGE, "script");
        let styles = hash_sources(PAGE, "style");
        let (icon_link, images) = match icon_path {
            Some(path) => (
                format!("<link rel=\"icon\" href=\"{path}\">\n"),
                "img-src 'self'; ",
            ),
            None => (String::new(), ""),
        };
        Self {
            body: PAGE.replacen(END_OF_HEAD, &(icon_link + END_OF_HEAD), 1),
            policy_without_hosts: format!(
                "default-src 'none'; script-src{scripts}; style-src{styles}; {images}\
                 base-uri 'none'; form-action 'none'; frame-ancestors 'none'; connect-src 'self'"
            ),
        }
    }

    pub fn body(&self) -> &[u8] {
        self.body.as_bytes()
    }

    pub fn content_security_policy(&self, host: Option<&[u8]>) -> String {
        let policy = &self.policy_without_hosts;
        match host.and_then(host_for_policy) {
            Some(host) => format!("{policy} ws://{host} wss://{host}"),
            None => policy.clone(),
        }
    }
}

fn hash_sources(page: &str, element: &str) -> String {
    inline_texts(page, element)
        .into_iter()
        .map(|text| format!(" 'sha256-{}'", STANDARD.encode(Sha256::digest(text))))
        .collect()
}

fn inline_texts<'p>(page: &'p str, element: &str) -> Vec<&'p str> {
    let closing = format!("</{element}>");
    page.split(&format!("<{element}>"))
        .skip(1)
        .filter_map(|rest| rest.split_once(&closing))
        .map(|(text, _)| text)
        .collect()
}

fn host_for_policy(host: &[u8]) -> Option<&str> {
    let host = std::str::from_utf8(host).ok()?;
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let is_label = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let is_port =
        |port: &str| port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok();
    let is_safe = name.len() <= MAX_HOST_NAME_BYTES
        && name.split('.').all(is_label)
        && port.is_none_or(is_port);
    is_safe.then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_PAGE_BYTES: usize = 40 * 1024;

    #[test]
    fn ページは小さく_改行は_lf_だけで_スクリプトとスタイルを_1_つずつ持つ() {
        assert!(PAGE.len() <= MAX_PAGE_BYTES, "{}", PAGE.len());
        assert!(!PAGE.contains('\r'));
        for element in ["script", "style"] {
            assert_eq!(inline_texts(PAGE, element).len(), 1, "{element}");
            assert_eq!(PAGE.matches(&format!("<{element}")).count(), 1, "{element}");
        }
    }

    #[test]
    fn ページは_外部リソースも_許可されない書き方も使わない() {
        let page = PAGE.to_ascii_lowercase();
        for unwanted in [
            " src=",
            "<link",
            "<img",
            "<iframe",
            "@import",
            " style=",
            " onclick=",
            " onload=",
            "javascript:",
            "http-equiv",
            "innerhtml",
            "outerhtml",
            "insertadjacent",
            "document.write",
            "eval(",
        ] {
            assert!(!page.contains(unwanted), "{unwanted}");
        }
        assert!(!inline_texts(&page, "style")[0].contains("url("));
        let outside_script = PAGE.replace(inline_texts(PAGE, "script")[0], "");
        assert!(!outside_script.contains("://"));
    }

    #[test]
    fn アイコンのパスがあるときだけ_それを指す要素を足し_同じホストの画像を許可する() {
        let without_icon = SearchPage::new(None);
        assert_eq!(without_icon.body(), PAGE.as_bytes());
        assert!(!without_icon.content_security_policy(None).contains("img-"));

        let with_icon = SearchPage::new(Some("/icon.png"));
        let page = std::str::from_utf8(with_icon.body()).unwrap();
        let link = "<link rel=\"icon\" href=\"/icon.png\">\n";
        let (before, after) = page.split_once(link).unwrap();
        assert_eq!([before, after].concat(), PAGE);
        assert!(after.starts_with("</head>\n<body"));
        assert_eq!(
            with_icon
                .content_security_policy(None)
                .replace(" img-src 'self';", ""),
            without_icon.content_security_policy(None)
        );
        assert_eq!(hash_sources(page, "script"), hash_sources(PAGE, "script"));
        assert_eq!(hash_sources(page, "style"), hash_sources(PAGE, "style"));
    }

    #[test]
    fn 要素の中身のハッシュを_許可する値にする() {
        let page = "<style>a</style><script>abc</script><p>b</p><script></script>";
        assert_eq!(inline_texts(page, "script"), ["abc", ""]);
        assert_eq!(
            hash_sources(page, "script"),
            " 'sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=' \
             'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='"
        );
        assert_eq!(hash_sources(page, "title"), "");
    }

    #[test]
    fn 接続先に足すのは_名前とポートだけの_host_に限る() {
        let page = SearchPage::new(None);
        let sources = |host: Option<&[u8]>| {
            let policy = page.content_security_policy(host);
            let (_, sources) = policy.split_once("; connect-src ").unwrap();
            sources.to_owned()
        };
        for host in [
            "relay.example",
            "RELAY-1.example:8443",
            "127.0.0.1:7777",
            "localhost",
        ] {
            assert_eq!(
                sources(Some(host.as_bytes())),
                format!("'self' ws://{host} wss://{host}")
            );
        }
        let too_long = "a.".repeat(MAX_HOST_NAME_BYTES);
        for host in [
            "",
            "*",
            "*.example",
            "a;script-src *",
            "a b",
            "a,b",
            "a/b",
            "user@a",
            "a'",
            "a_b",
            "a..b",
            "a.",
            "a:",
            "a:+80",
            "a:80:80",
            "a:65536",
            "a:*",
            "[::1]:7777",
            "日本.example",
            too_long.as_str(),
        ] {
            assert_eq!(sources(Some(host.as_bytes())), "'self'", "{host}");
        }
        assert_eq!(sources(Some(b"\xff")), "'self'");
        assert_eq!(sources(None), "'self'");
    }
}
