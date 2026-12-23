#![allow(dead_code)]

use sabotenic_search::{MemoryIndex, Merger, NormalizedText, Segment};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn rank_below(&mut self, n: usize) -> usize {
        (((n + 1) as f64).powf(self.unit()) as usize).clamp(1, n) - 1
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

const NOUNS: &str = "今日 明日 昨日 自分 時間 仕事 人間 世界 日本 東京 天気 電車 写真 動画 音楽 映画 猫 犬 鳥 魚 \
    朝 昼 夜 雨 雪 風 空 海 山 川 花 本 店 駅 家 車 道 水 酒 肉 米 茶 夢 声 目 手 足 頭 心 体 \
    会社 学校 大学 先生 学生 友達 家族 子供 部屋 電話 携帯 画面 機能 設定 開発 実装 言語 環境 問題 質問 回答 \
    情報 記事 投稿 検索 接続 通信 暗号 技術 科学 研究 計算 機械学習 人工知能 分散 自由 社会 政治 経済 歴史 文化 \
    京都 大阪 北海道 東京都 京都府 福岡 名古屋 横浜 神戸 沖縄 旅行 温泉 料理 野菜 果物 珈琲 紅茶 朝食 昼食 夕食 \
    健康 病院 運動 散歩 睡眠 風呂 掃除 洗濯 買い物 値段 給料 税金 銀行 投資 株価 円安 物価 電気 電池 充電 \
    季節 春 夏 秋 冬 正月 年末 休日 週末 平日 午前 午後 深夜 早朝 毎日 最近 最高 最初 最後 全部 一部 \
    気持ち 気分 元気 感謝 応援 期待 希望 不安 心配 失敗 成功 努力 才能 趣味 読書 絵 漫画 小説 作品 作者 \
    新聞 雑誌 番組 放送 試合 野球 選手 優勝 大会 会場 公演 曲 歌 歌詞 演奏 楽器 舞台 衣装 限定 発売 予約";

const KATAKANA: &str = "リレー サーバー クライアント アプリ スマホ パソコン ゲーム アニメ コーヒー ラーメン カレー パン ケーキ \
    チョコレート ビール ニュース イベント アカウント フォロー タイムライン プログラム コード バグ テスト エラー データ \
    ネットワーク インターネット セキュリティ ビットコイン ライトニング プロトコル ノード キャラクター ストーリー ライブ チケット \
    グッズ デザイン イラスト カメラ レンズ バッテリー キーボード マウス モニター ケーブル バス タクシー ホテル レストラン \
    スーパー コンビニ メニュー サイズ カラー セール ポイント サービス システム ユーザー メッセージ リンク ページ ファイル";

const ENGLISH: &str = "the to and a of in is it you that for on with this are be have my not but was just \
    can we so me all if at like do your what from about get one out more will up time people good no new how \
    now know think really see day they has when who make today want need love work great world going back \
    nostr relay client bitcoin lightning zap note protocol server code test release update version bug fix \
    open source software project build run fast slow memory disk index search event key public private \
    coffee music movie photo game book food water house city street train car morning night weekend friend \
    family money market price free freedom privacy network node wallet android linux windows rust python \
    question answer problem idea story video image link post thread follow block mute list message chat";

const LATIN_IN_JAPANESE: &str = "Nostr AI PC Windows Linux Rust GitHub iPhone Android YouTube URL API NIP JSON SNS CPU GPU VPS OK LINE";

const PARTICLES: &[&str] = &[
    "は",
    "が",
    "を",
    "に",
    "で",
    "と",
    "の",
    "も",
    "の",
    "から",
    "まで",
    "には",
    "では",
    "とか",
    "って",
    "より",
    "だけ",
    "など",
    "という",
];

const VERBS: &str = "食べ 見 行っ 買っ 使っ 作っ 考え 書い 読ん 聞い 話し 始め 終わっ 忘れ 覚え 寝 起き 帰っ 遊ん 歩い 調べ \
    試し 直し 動い 止まっ 届い 送っ 待っ 思っ 感じ 楽しん 続け 変え 選ん 増え 減っ 出かけ 頼ん 届け 見つけ 教え";

const ENDINGS: &[&str] = &[
    "た",
    "ています",
    "てる",
    "ました",
    "たい",
    "てみた",
    "てください",
    "たけど",
    "たので",
    "ている",
    "てしまった",
    "たら",
    "てもいい",
    "たかもしれない",
    "ておきます",
    "てきた",
    "たよ",
    "たね",
    "たんだけど",
    "ていきたい",
];

const PREDICATES: &[&str] = &[
    "です",
    "ですね",
    "でした",
    "だ",
    "だよ",
    "だった",
    "がいい",
    "が好き",
    "がすごい",
    "がない",
    "がある",
    "があります",
    "が必要です",
    "なのかな",
    "かもしれない",
    "が楽しみ",
    "が欲しい",
    "が気になる",
    "は難しい",
    "は面白い",
    "が多い",
    "が高い",
    "はどうですか",
    "じゃない",
];

const OPENERS: &[&str] = &[
    "おはようございます",
    "おはよう",
    "こんにちは",
    "おやすみなさい",
    "ありがとうございます",
    "そういえば",
    "なるほど",
    "やっぱり",
    "とりあえず",
    "たぶん",
    "もう",
    "まだ",
    "ちょっと",
    "めっちゃ",
    "すごく",
    "ようやく",
    "やっと",
    "なんか",
    "ほんとに",
    "えっ",
    "あと",
    "でも",
    "だから",
    "ということで",
];

const EMOJI: &[&str] = &[
    "😀", "😂", "🤣", "😊", "😍", "😭", "🙏", "👍", "🎉", "🔥", "✨", "❤️", "🤔", "😇", "☕", "🍜",
    "🐱", "🐶", "🌸", "⚡", "🫂", "💜", "🚀", "👀",
];

const COMMON_KANJI: &str = "日一国会人年大十二本中長出三同時政事自行社見月分議後前民生連五発間対上部東者党地合市業内相方四定今回新場金員\
    九入選立開手米力学問高代明実円関決子動京全目表戦経通外最言氏現理調体化田当八六約主題下首意法不来作性的要用制治度務強気小七\
    成期公野協取都和統以機平総加山思家話世受区領多県続進正安設保改数記院女初北午指権心界支第産結百派点教報済書府活原先共得解名\
    交資予川向際査勝面委告軍文反元重近千考判認画海参売利組知案道信策集在件団別物側任引使求所次水半品昨論計死官増係感特情投示変\
    打男基私各始島直両朝革価式確村提運終挙果西勢減台広容必応演電歳住争談能無再位置企真流格有疑口過局少放税検藤町常校料沢裁状工\
    建語球営空職証土与急止送援供可役構木割聞身費付施切由説転食比難防補車優夫研収断井何南石足違消境神番規術護展態導鮮備宅害配副\
    算視条幹独警宮究育席輸訪楽起万着乗店述残想線率病農州武声質念待試族象銀域助労例衛然早張映限親額監環験追審商葉義伝働形景落欧\
    担好退準賞訴辺造英被株頭技低毎医復仕去姿味負閣韓渡失移差衆個門写評課末守若脳極種美岡影命含福蔵量望松非撃佐核観察整段横融型";

const SYLLABLES: &[&str] = &[
    "ア", "イ", "ウ", "カ", "キ", "ク", "コ", "サ", "シ", "ス", "セ", "タ", "ト", "テ", "ナ", "ネ",
    "ハ", "フ", "マ", "ミ", "ム", "メ", "ラ", "リ", "ル", "レ", "ロ", "ン", "ー", "ッ", "ガ", "グ",
    "ジ", "デ", "ド", "バ", "ブ", "パ", "プ", "ポ",
];

const ONSETS: &[&str] = &[
    "b", "c", "d", "f", "g", "h", "k", "l", "m", "n", "p", "r", "s", "t", "v", "w", "st", "tr",
    "pl", "ch", "sh", "th", "br", "gr", "",
];
const VOWELS: &[&str] = &["a", "e", "i", "o", "u", "ea", "ou", "ai", "ee", "io"];
const CODAS: &[&str] = &[
    "", "n", "r", "s", "t", "l", "ng", "ck", "nd", "st", "ment", "tion", "ed",
];

pub struct Corpus {
    seed: u64,
    nouns: Vec<String>,
    katakana: Vec<String>,
    english: Vec<String>,
    verbs: Vec<&'static str>,
    latin: Vec<&'static str>,
}

fn words(table: &str, wanted: usize, mut invent: impl FnMut() -> String) -> Vec<String> {
    let mut words: Vec<String> = table.split_whitespace().map(str::to_owned).collect();
    while words.len() < wanted {
        words.push(invent());
    }
    words
}

impl Corpus {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let kanji: Vec<char> = COMMON_KANJI
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let nouns = words(NOUNS, 5000, || {
            let len = if rng.chance(80) { 2 } else { 3 };
            (0..len)
                .map(|_| kanji[rng.rank_below(kanji.len())])
                .collect()
        });
        let katakana = words(KATAKANA, 1500, || {
            (0..3 + rng.below(3)).map(|_| rng.pick(SYLLABLES)).collect()
        });
        let english = words(ENGLISH, 4000, || {
            let mut word = String::new();
            for _ in 0..1 + rng.below(3) {
                word.push_str(rng.pick(ONSETS));
                word.push_str(rng.pick(VOWELS));
            }
            word + rng.pick(CODAS)
        });
        Self {
            seed,
            nouns,
            katakana,
            english,
            verbs: VERBS.split_whitespace().collect(),
            latin: LATIN_IN_JAPANESE.split_whitespace().collect(),
        }
    }

    fn noun<'a>(&'a self, rng: &mut Rng) -> &'a str {
        match rng.below(100) {
            0..68 => &self.nouns[rng.rank_below(self.nouns.len())],
            68..92 => &self.katakana[rng.rank_below(self.katakana.len())],
            _ => rng.pick(&self.latin),
        }
    }

    fn japanese_sentence(&self, rng: &mut Rng, text: &mut String) {
        if rng.chance(25) {
            text.push_str(rng.pick(OPENERS));
            if rng.chance(50) {
                text.push('、');
            }
        }
        for _ in 0..1 + rng.below(3) {
            text.push_str(self.noun(rng));
            text.push_str(rng.pick(PARTICLES));
        }
        if rng.chance(60) {
            text.push_str(rng.pick(&self.verbs));
            text.push_str(rng.pick(ENDINGS));
        } else {
            text.push_str(self.noun(rng));
            text.push_str(rng.pick(PREDICATES));
        }
        text.push_str(rng.pick(&["。", "。", "。", "！", "？", "\n", "", "w", "…", "、"]));
    }

    fn english_sentence(&self, rng: &mut Rng, text: &mut String) {
        for n in 0..4 + rng.below(9) {
            let word = &self.english[rng.rank_below(self.english.len())];
            if n == 0 {
                text.push_str(&word[..1].to_uppercase());
                text.push_str(&word[1..]);
            } else {
                text.push(' ');
                text.push_str(word);
            }
        }
        text.push_str(rng.pick(&[". ", ". ", "! ", "? ", "\n", ", "]));
    }

    pub fn post(&self, n: u64) -> String {
        let mut rng = Rng::new(self.seed ^ n.wrapping_mul(0xD6E8_FEB8_6659_FD93));
        let is_japanese = rng.chance(78);
        let wanted_chars = 50 + rng.below(151);
        let mut text = String::new();
        while text.chars().count() < wanted_chars {
            if is_japanese {
                self.japanese_sentence(&mut rng, &mut text);
            } else {
                self.english_sentence(&mut rng, &mut text);
            }
            if rng.chance(10) {
                text.push_str(rng.pick(EMOJI));
            }
        }
        if rng.chance(8) {
            text.push_str(" #");
            text.push_str(self.noun(&mut rng));
        }
        if rng.chance(12) {
            text.push_str("\nhttps://image.example.com/");
            for _ in 0..4 {
                text.push_str(&format!("{:016x}", rng.next()));
            }
            text.push_str(".jpg");
        }
        text
    }
}

pub const SEED: u64 = 20_261_223;

pub fn id_of(n: u64) -> u64 {
    1 + n * 3 + n % 2
}

pub fn wanted_docs() -> Vec<u64> {
    let wanted = std::env::var("SEARCH_DOCS").unwrap_or_default();
    let wanted: Vec<u64> = (wanted.split(','))
        .filter_map(|docs| docs.parse().ok())
        .collect();
    if wanted.is_empty() {
        vec![100_000]
    } else {
        wanted
    }
}

pub const QUERIES: &[(&str, &str)] = &[
    ("ja_1", "猫"),
    ("ja_1_common", "の"),
    ("ja_2", "東京"),
    ("ja_4", "機械学習"),
    ("ja_6_common", "かもしれない"),
    ("en", "bitcoin"),
    ("en_2", "ai"),
    ("ja_and_ja", "東京 天気"),
    ("ja_and_en", "リレー rust"),
    ("en_and_en", "bitcoin relay"),
    ("common_ja", "です"),
    ("common_en", "the"),
    ("absent_gram", "龘靐"),
    ("absent_pair", "東京 zzz"),
    ("never_together", "です the"),
];

pub fn memory_of(corpus: &Corpus, docs: std::ops::Range<u64>) -> MemoryIndex {
    let mut index = MemoryIndex::new();
    let mut text = NormalizedText::default();
    for n in docs {
        text.set(&corpus.post(n));
        index.add(id_of(n), &text).expect("番号の順に足している");
    }
    index
}

pub fn merge_all(parts: &[Vec<u8>], steps: usize) -> Vec<u8> {
    let parts: Vec<Segment<'_>> = (parts.iter())
        .map(|bytes| Segment::open(bytes).expect("作ったばかりの区分"))
        .collect();
    let mut merger = Merger::new(&parts).expect("番号の範囲は重ならない");
    let mut merged = Vec::new();
    while (merger.advance(steps, |_| true, &mut merged)).expect("作ったばかりの区分") {}
    merged
}
