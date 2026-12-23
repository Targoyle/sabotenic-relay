# sabotenic-geoip

MMDB 形式（MaxMind DB File Format 2.0）のデータベースから、アドレスの国を引く。
入出力もランタイムも持たない。
ファイルの中身のバイト列を渡して開き、`IpAddr` を渡すと、国の ISO 3166-1 の 2 文字のコードが返る。

GeoLite2-Country、GeoLite2-City のように、記録の `country.iso_code` に国を入れるデータベースを読める。
データベースのファイルは、このリポジトリに入れない。配布元の利用条件に従って、使う人が用意する。

## 使い方

```rust
let database = CountryDatabase::open(bytes)?;
let country: Option<CountryCode> = database.country(address)?;
```

| 名前 | 内容 |
| ---- | ---- |
| `CountryDatabase::open(bytes: B) -> Result<Self, DatabaseError>` | 開く。`B` は `AsRef<[u8]>`（`Vec<u8>`、`&[u8]` など）。中身は写さない |
| `CountryDatabase::country(&self, IpAddr) -> Result<Option<CountryCode>, DatabaseError>` | 国を引く。載っていなければ `None`。確保はしない |
| `CountryDatabase::countries(&self) -> Result<BTreeSet<CountryCode>, DatabaseError>` | 木の行き先をすべて読み、載っている国の一覧を返す。壊れた記録が 1 つでもあればエラー |
| `CountryDatabase::build_epoch(&self) -> u64` | データベースが作られた時刻（UNIX 時間の秒） |
| `CountryCode::from_letters(&[u8]) -> Option<CountryCode>` | 英字 2 文字から作る。小文字は大文字にそろえる |
| `CountryCode::as_str(&self) -> &str`、`Display` | 大文字 2 文字 |
| `DatabaseError` | 開けない理由と、記録を読めない理由 |

`open` が確認するのは、メタデータと、木の大きさ、木とデータの間の区切り、IPv4 の部分の根までである。
記録の中身は、`country` で引いたときに初めて読む。
信用できないファイルや、書きかけかもしれないファイルは、使い始める前に `countries` を 1 回呼んで、全体を読めることを確認する。
国の一覧が空なら、国を載せていない種類のデータベース（AS 番号のものなど）である。

`countries` でも見つからない壊れ方が 1 つある。
木が循環しているか、アドレスのビットの数より深いときで、そこに当たったアドレスでは、`country` が `DatabaseError::TreeTooDeep` を返す。

## 形式のどこまでを読むか

| 部分 | 扱い |
| ---- | ---- |
| メタデータ | 末尾の 128 KiB から、最後の印を探す。使うのは `binary_format_major_version`（2 だけ）、`node_count`、`record_size`、`ip_version`、`build_epoch`。無いか、重なっていれば断る。ほかの項目は読み飛ばす |
| 探索木 | レコードの大きさ 24、28、32 ビット |
| データ | `country` と `iso_code` のキーをたどる。値は、直接書いてあっても、ポインターでもよい。ほかの値は、型と大きさだけを見て読み飛ばす |
| 使わない項目 | `registered_country`、`represented_country`、`continent`、名前、位置 |

- `registered_country` は、アドレスを登録した組織の国で、使っている場所の国とは限らないので使わない。
  `country` が無い記録は、載っていないものとする。
- `iso_code` が英字 2 文字でなければ、載っていないものとする。
  `country` か `iso_code` の型が違うとき（`country` に文字列を直接入れるデータベースなど）は、エラーにする。
  載っていないものとすると、形の違うデータベースを使っていることに気づけないためである。
- 仕様で使われていないと書かれている型（データのキャッシュと、終わりの印）と、定義されていない型は断る。

### IPv4 と IPv6

- IPv6 の木では、IPv4 のアドレスは `::/96` に入っている。
  IPv4 を引くときは、96 ビット分をたどったところから始める。この場所は、開いたときに 1 回だけ求める。
- IPv4 を写した IPv6（`::ffff:0:0/96`）は、IPv4 として引く。
  仕様は、木の中で IPv4 の根を指すかどうかを、作る側に任せている。指していない木でも、同じ答えになる。
- 6to4（`2002::/16`）は、木のとおりに引く。木が IPv4 の根を指していれば、中の IPv4 の国になる。
- Teredo（`2001::/32`）は、木のとおりに引く。
  仕様は、中の IPv4 を取り出して引くことを読む側に任せているが、その処理は入れていない。木に無ければ、載っていないものになる。
- IPv4 だけの木で IPv6 を引くと、載っていないものとする。

## 設計の判断

### 自分で書く

依存は足していない。
要るのは、木をたどることと、2 つのキーを引くことだけで、形式の仕様も公開されている。
自分で書くと、読む手間の上限と、国以外を読み飛ばすことを、用途に合わせて決められる。

### 壊れたファイルと、悪意のあるファイル

どの読み取りも範囲を確認し、外れたら `DatabaseError` を返す。

- **木の大きさの偽り**：ノードの数とレコードの大きさから求めた木の長さが、ファイルに収まり、その直後に 0 が 16 バイト並んでいることを、開くときに確認する。
- **木の循環**：たどるのは、アドレスのビットの数（多くて 128）までにする。
- **ポインターの循環**：ポインターの先がポインターなら断る（仕様で禁じられている）。
  読み飛ばすときは、ポインターをたどらない。たどるのは、記録、キー、`country`、`iso_code` の値だけなので、回り続けない。
- **深い入れ子**：読み飛ばすときは、残りの項目の数を数えるだけで、再帰をしない。
- **名乗る数の偽り**：名乗った数で確保をしない。
  1 回の検索で読む項目は 65,536 個（仕様が勧める値）、`countries` 全体では 2 の 28 乗個までにする。
- 確保をするのは `countries` だけで、読んだ記録の印に、データの部分の 8 分の 1 の大きさを使う。

## feature `compose`

小さなデータベースを組み立てる `compose::Composer` を足す。テストと計測で使う。
組み立てる側は、入力の誤りで panic する。リレー本体では有効にしない。

```toml
[dev-dependencies]
sabotenic-geoip = { workspace = true, features = ["compose"] }
```

```rust
let bytes = Composer::new(RecordSize::Bits28)
    .with_ipv4_aliases()
    .country("192.0.2.0".parse()?, 24, country)
    .compose();
```

## テストと計測

```sh
cargo test -p sabotenic-geoip
cargo bench -p sabotenic-geoip --bench lookup
```

- `src/` の中のテストは、仕様の本文にある例の数値と、手で書いたバイト列で、項目とノードの読み方を確認する。
  `Composer` と読む側が同じ間違いをしていても、ここで見つかる。
- `tests/lookup.rs` は、組み立てたデータベースと、手で並べた壊れたデータベースを引く。
- `tests/properties.rs` は、引いた結果が元の対応表と一致することと、任意のバイト列や、一部を書き換えたデータベースで panic しないことを確認する（proptest）。
- 第三者が配布しているデータベースでは確認していない。
- 計測の数値は `docs/benchmarks.md` にある。

## unsafe の前提

`unsafe` は使っていない。
`src/lib.rs` の `#![forbid(unsafe_code)]` で禁止している。
