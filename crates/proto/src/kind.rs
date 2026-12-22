//! kind の分類（NIP-01）。

/// 削除の依頼（NIP-09）。
pub const KIND_DELETION: u16 = 5;

/// リレーが kind ごとに変える保存の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KindClass {
    /// すべて保存する。
    Regular,
    /// 公開鍵と kind の組ごとに、最新の 1 件だけを保存する。
    Replaceable,
    /// 保存しない。購読中の接続へ配信するだけ。
    Ephemeral,
    /// 公開鍵、kind、`d` タグの値の組ごとに、最新の 1 件だけを保存する。
    Addressable,
}

/// kind を分類する。NIP-01 が範囲を決めていない kind は [`KindClass::Regular`] として扱う。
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
