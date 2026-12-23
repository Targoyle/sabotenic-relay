pub const KIND_DELETION: u16 = 5;
pub const KIND_REPOST: u16 = 6;
pub const KIND_GENERIC_REPOST: u16 = 16;
pub const KIND_VANISH: u16 = 62;
pub const KIND_GIFT_WRAP: u16 = 1059;
pub const KIND_AUTHENTICATION: u16 = 22242;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KindClass {
    Regular,
    Replaceable,
    Ephemeral,
    Addressable,
}

pub const fn classify(kind: u16) -> KindClass {
    match kind {
        0 | 3 | 10000..=19999 => KindClass::Replaceable,
        20000..=29999 => KindClass::Ephemeral,
        30000..=39999 => KindClass::Addressable,
        _ => KindClass::Regular,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 範囲の境界() {
        use KindClass::*;
        let cases = [
            (0, Replaceable),
            (1, Regular),
            (2, Regular),
            (3, Replaceable),
            (4, Regular),
            (5, Regular),
            (9999, Regular),
            (10000, Replaceable),
            (19999, Replaceable),
            (20000, Ephemeral),
            (29999, Ephemeral),
            (30000, Addressable),
            (39999, Addressable),
            (40000, Regular),
            (65535, Regular),
        ];
        for (kind, class) in cases {
            assert_eq!(classify(kind), class, "kind {kind}");
        }
    }
}
