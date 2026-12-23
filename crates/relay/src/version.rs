const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BUILD_ID_BYTES: usize = 64;

pub fn version() -> String {
    with_build_id(option_env!("SABOTENIC_RELAY_BUILD_ID"))
}

fn with_build_id(build_id: Option<&str>) -> String {
    match build_id.filter(|id| is_build_id(id)) {
        Some(id) => format!("{PACKAGE_VERSION}+{id}"),
        None => PACKAGE_VERSION.to_owned(),
    }
}

fn is_build_id(text: &str) -> bool {
    (1..=MAX_BUILD_ID_BYTES).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ビルドの識別子を_使える文字だけでできているときに足す() {
        let longest = "a".repeat(MAX_BUILD_ID_BYTES);
        for id in ["43e9063", "2026-12-23.1", "A", longest.as_str()] {
            assert_eq!(with_build_id(Some(id)), format!("{PACKAGE_VERSION}+{id}"));
        }
        let too_long = "a".repeat(MAX_BUILD_ID_BYTES + 1);
        for id in [
            "",
            " ",
            "a b",
            "a+b",
            "a_b",
            "a/b",
            "a\n",
            "\"",
            "識別子",
            too_long.as_str(),
        ] {
            assert_eq!(with_build_id(Some(id)), PACKAGE_VERSION, "{id:?}");
        }
        assert_eq!(with_build_id(None), PACKAGE_VERSION);
    }
}
