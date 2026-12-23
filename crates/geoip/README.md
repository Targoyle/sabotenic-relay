# sabotenic-geoip

MMDB 形式（MaxMind DB File Format 2.0）のデータベースから、IP アドレスの国を検索する。
入出力もランタイムも持たない。
ファイル内容のバイト列を渡して開き、`IpAddr` を渡すと ISO 3166-1 の 2 文字の国コードが返る。

GeoLite2-Country や GeoLite2-City のように、レコードの `country.iso_code` に国コードを格納するデータベースを読める。
データベースファイルはこのリポジトリに含めない。配布元の利用条件に従って利用者が用意する。

## 使い方

```rust
let database = CountryDatabase::open(bytes)?;
let country: Option<CountryCode> = database.country(address)?;
```

| 名前 | 内容 |
| ---- | ---- |
| `CountryDatabase::open(bytes: B) -> Result<Self, DatabaseError>` | 開く。`B` は `AsRef<[u8]>`（`Vec<u8>`、`&[u8]` など）。中身はコピーしない |
| `CountryDatabase::country(&self, IpAddr) -> Result<Option<CountryCode>, DatabaseError>` | 国を検索する。未収録なら `None`。メモリ確保はしない |
| `CountryDatabase::countries(&self) -> Result<BTreeSet<CountryCode>, DatabaseError>` | 木の全ノード先を読み、収録されている国の一覧を返す。壊れたレコードが 1 つでもあればエラー |
| `CountryDatabase::build_epoch(&self) -> u64` | データベースの作成時刻（UNIX 時刻の秒） |
| `CountryCode::from_letters(&[u8]) -> Option<CountryCode>` | 英字 2 文字から生成する。小文字は大文字に正規化する |
| `CountryCode::as_str(&self) -> &str`、`Display` | 大文字 2 文字 |
| `DatabaseError` | オープン失敗およびレコード読み取り失敗の理由 |

`open` が検証するのは、メタデータ、木のサイズ、木とデータ領域の境界、および IPv4 部分のルートノードまでである。
レコードの中身は `country` で検索したときに初めて読む。
信用できないファイルや書き込み中の可能性があるファイルは、使用開始前に `countries` を 1 回呼び、全体を読めることを確認する。
国の一覧が空なら、国情報を含まない種類のデータベース（AS 番号データベースなど）である。

`countries` でも検出できない破損が 1 つある。
木が循環しているかアドレスのビット長より深い場合であり、該当アドレスでは `country` が `DatabaseError::TreeTooDeep` を返す。

## 形式のどこまでを読むか

| 部分 | 扱い |
| ---- | ---- |
| メタデータ | 末尾の 128 KiB から最後のマーカーを探す。使うのは `binary_format_major_version`（2 のみ）、`node_count`、`record_size`、`ip_version`、`build_epoch`。欠落または重複があれば拒否する。ほかの項目は読み飛ばす |
| 探索木 | レコード長 24、28、32 ビット |
| データ | `country` と `iso_code` のキーをたどる。値は直接記述でもポインターでもよい。ほかの値は型とサイズだけを確認して読み飛ばす |
| 使わない項目 | `registered_country`、`represented_country`、`continent`、名前、位置 |

- `registered_country` はアドレスを登録した組織の国であり、使用地域の国とは限らないため使わない。
  `country` が無いレコードは未収録とする。
- `iso_code` が英字 2 文字でなければ未収録とする。
  `country` または `iso_code` の型が異なる場合（`country` に文字列を直接格納するデータベースなど）はエラーにする。
  未収録扱いとすると、形式の異なるデータベースを使っていることに気づけないためである。
- 仕様で未使用とされている型（データのキャッシュと終端マーカー）および未定義の型は拒否する。

### IPv4 と IPv6

- IPv6 の木では、IPv4 アドレスは `::/96` の下にある。
  IPv4 を検索するときは、96 ビット分をたどった位置から開始する。この位置はオープン時に 1 回だけ求める。
- IPv4 射影 IPv6 アドレス（`::ffff:0:0/96`）は IPv4 として検索する。
  木の中で IPv4 のルートノードを指すかどうかは仕様上、生成側の裁量に任されているが、指していない木でも同じ結果になる。
- 6to4（`2002::/16`）は木構造どおりに検索する。木が IPv4 のルートを指していれば、内部の IPv4 アドレスの国になる。
- Teredo（`2001::/32`）は木構造どおりに検索する。
  内部の IPv4 アドレスを取り出して検索する処理は仕様上、読み取り側の裁量に任されているが、このクレートには実装していない。木に無ければ未収録になる。
- IPv4 のみの木で IPv6 を検索すると未収録とする。

## 設計判断

### 自前実装

外部依存は追加していない。
必要な処理は木の探索と 2 つのキーのルックアップだけであり、形式仕様も公開されている。
自前実装にすることで、読み取り処理コストの上限や国以外の項目の読み飛ばしを用途に合わせて制御できる。

### 破損ファイルと悪意のあるファイル

どの読み取りも境界チェックを行い、範囲外なら `DatabaseError` を返す。

- **木のサイズ偽装**：ノード数とレコード長から算出した木のバイト長がファイル内に収まり、その直後に 0 が 16 バイト並んでいることをオープン時に検証する。
- **木の循環**：探索深度はアドレスのビット長（最大 128）までとする。
- **ポインターの循環**：ポインターの先がポインターであれば拒否する（仕様で禁止されている）。
  読み飛ばし時はポインターをたどらず、たどるのはレコード、キー、`country`、`iso_code` の値のみなので無限ループしない。
- **深い入れ子**：読み飛ばし時は残りの要素数を数えるだけで再帰しない。
- **ヘッダーに記載された要素数の偽装**：記載された要素数でメモリを確保しない。
  1 回の検索で読む項目は 65,536 個（仕様の推奨値）、`countries` 全体では 2 の 28 乗個までとする。
- メモリを確保するのは `countries` のみであり、参照済みレコードのマーカーにデータ領域の 8 分の 1 のサイズを使う。

## feature `compose`

小さなデータベースを組み立てる `compose::Composer` を追加する。テストとベンチマークで使う。
入力エラー時には panic する。リレー本体では有効にしない。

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

## テストとベンチマーク

```sh
cargo test -p sabotenic-geoip
cargo bench -p sabotenic-geoip --bench lookup
```

- `src/` 内のテストは、仕様本文の例示値と手書きのバイト列で項目とノードの読み方を確認する。
  `Composer` と読み取り側が同じ誤りを犯していても、ここで検出できる。
- `tests/lookup.rs` は、組み立てたデータベースと手組みの破損データベースを検索する。
- `tests/properties.rs` は、検索結果が元の対応表と一致することと、任意のバイト列や一部改変したデータベースで panic しないことを確認する（proptest）。
- 第三者が配布しているデータベースでは検証していない。
- ベンチマークの数値は `docs/benchmarks.md` にある。

## unsafe の前提

`unsafe` は使っていない。
`src/lib.rs` の `#![forbid(unsafe_code)]` で禁止している。
