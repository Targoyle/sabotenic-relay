//! イベントの型。

/// イベントの ID（SHA-256 の 32 バイト）。
pub type Id = [u8; 32];
/// 公開鍵（x 座標だけの 32 バイト）。
pub type Pubkey = [u8; 32];
/// 署名（BIP-340 の 64 バイト）。
pub type Sig = [u8; 64];

/// 1 件のイベントを所有する形。
///
/// この型は、中身が正しいことを保証しない。ID と署名の検証は別の関数がする。
/// 保存と照合はこの型のフィールドを直接読むので、フィールドの名前と型は変えない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: Id,
    pub pubkey: Pubkey,
    /// UNIX 時刻（秒）。
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: Sig,
}

/// フィルターとの照合に必要な項目を取り出すインターフェース。
///
/// 所有する形の [`Event`] と、保存した記録の両方が実装する。
/// 保存した記録を JSON に戻さずに照合できるようにするためである。
pub trait EventView {
    fn id(&self) -> &Id;
    fn pubkey(&self) -> &Pubkey;
    fn created_at(&self) -> u64;
    fn kind(&self) -> u16;
    /// 索引の対象になるタグを、(名前, 値) の組で順に返す。
    ///
    /// 対象は、名前が英字 1 文字（`a` から `z`、`A` から `Z`）で、値（2 番目の要素）を持つタグ。
    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])>;
}

impl Event {
    /// 名前が `name` の最初のタグの値（2 番目の要素）。
    pub fn tag_value(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().is_some_and(|n| n == name))
            .and_then(|t| t.get(1))
            .map(String::as_str)
    }

    /// `d` タグの値。無ければ空文字列（NIP-01 の決まり）。
    pub fn d_tag(&self) -> &str {
        self.tag_value("d").unwrap_or("")
    }

    /// `expiration` タグの時刻（NIP-40）。数値として読めなければ無いものとして扱う。
    pub fn expiration(&self) -> Option<u64> {
        self.tag_value("expiration")?.parse().ok()
    }
}

impl EventView for Event {
    fn id(&self) -> &Id {
        &self.id
    }

    fn pubkey(&self) -> &Pubkey {
        &self.pubkey
    }

    fn created_at(&self) -> u64 {
        self.created_at
    }

    fn kind(&self) -> u16 {
        self.kind
    }

    fn indexed_tags(&self) -> impl Iterator<Item = (u8, &[u8])> {
        self.tags.iter().filter_map(|t| {
            let name = t.first()?.as_bytes();
            let value = t.get(1)?;
            (name.len() == 1 && name[0].is_ascii_alphabetic()).then(|| (name[0], value.as_bytes()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(tags: &[&[&str]]) -> Event {
        Event {
            id: [1; 32],
            pubkey: [2; 32],
            created_at: 1_700_000_000,
            kind: 1,
            tags: tags
                .iter()
                .map(|t| t.iter().map(|s| s.to_string()).collect())
                .collect(),
            content: String::new(),
            sig: [3; 64],
        }
    }

    #[test]
    fn indexed_tags_は英字1文字で値を持つタグだけを返す() {
        let ev = event(&[
            &["e", "aa", "wss://example.invalid"],
            &["p"],
            &["title", "x"],
            &["P", "bb"],
            &["1", "cc"],
            &[],
            &["t", ""],
        ]);
        let got: Vec<(u8, Vec<u8>)> = ev.indexed_tags().map(|(n, v)| (n, v.to_vec())).collect();
        assert_eq!(
            got,
            vec![
                (b'e', b"aa".to_vec()),
                (b'P', b"bb".to_vec()),
                (b't', b"".to_vec())
            ]
        );
    }

    #[test]
    fn d_tag_は無ければ空文字列() {
        assert_eq!(event(&[]).d_tag(), "");
        assert_eq!(event(&[&["d"]]).d_tag(), "");
        assert_eq!(event(&[&["d", "x"], &["d", "y"]]).d_tag(), "x");
    }

    #[test]
    fn expiration_は数値だけを読む() {
        assert_eq!(
            event(&[&["expiration", "1700000100"]]).expiration(),
            Some(1_700_000_100)
        );
        assert_eq!(event(&[&["expiration", "soon"]]).expiration(), None);
        assert_eq!(event(&[]).expiration(), None);
    }
}
