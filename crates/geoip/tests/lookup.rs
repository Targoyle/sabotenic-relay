use std::net::IpAddr;

use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_geoip::{CountryCode, CountryDatabase, DatabaseError};

const RECORD_SIZES: [RecordSize; 3] = [RecordSize::Bits24, RecordSize::Bits28, RecordSize::Bits32];

fn code(text: &str) -> CountryCode {
    CountryCode::from_letters(text.as_bytes()).unwrap()
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn with_networks(composer: Composer, networks: &[(&str, u32, &str)]) -> Composer {
    networks
        .iter()
        .fold(composer, |composer, (address, prefix_len, country)| {
            composer.country(ip(address), *prefix_len, code(country))
        })
}

fn found<B: AsRef<[u8]>>(database: &CountryDatabase<B>, address: &str) -> String {
    let country = database.country(ip(address)).unwrap();
    country.map_or("-".to_owned(), |country| country.to_string())
}

#[test]
fn ipv4_と_ipv6_の_いちばん狭い範囲の国を返す() {
    for record_size in RECORD_SIZES {
        let networks = [
            ("192.0.2.0", 24, "JP"),
            ("192.0.2.128", 25, "US"),
            ("192.0.2.200", 32, "FR"),
            ("2001:db8::", 32, "DE"),
            ("2001:db8:1::", 48, "JP"),
        ];
        let bytes = with_networks(Composer::new(record_size), &networks).compose();
        let database = CountryDatabase::open(&bytes).unwrap();
        for (address, country) in [
            ("192.0.2.1", "JP"),
            ("192.0.2.127", "JP"),
            ("192.0.2.128", "US"),
            ("192.0.2.200", "FR"),
            ("192.0.2.201", "US"),
            ("192.0.3.0", "-"),
            ("2001:db8::1", "DE"),
            ("2001:db8:1::1", "JP"),
            ("2001:db8:2::1", "DE"),
            ("2001:db9::1", "-"),
        ] {
            assert_eq!(found(&database, address), country, "{address}");
        }
        assert_eq!(database.build_epoch(), 1_700_000_000);
        let countries: Vec<_> = database.countries().unwrap().into_iter().collect();
        assert_eq!(countries, [code("DE"), code("FR"), code("JP"), code("US")]);
    }
}

#[test]
fn ipv4_を写した_ipv6_は_木に写しが無くても_ipv4_として引く() {
    let networks = [("192.0.2.0", 24, "JP"), ("2001:db8::", 32, "DE")];
    for record_size in RECORD_SIZES {
        let plain = with_networks(Composer::new(record_size), &networks);
        for composer in [plain.clone(), plain.with_ipv4_aliases()] {
            let database = CountryDatabase::open(composer.compose()).unwrap();
            assert_eq!(found(&database, "::ffff:192.0.2.1"), "JP");
            assert_eq!(found(&database, "::ffff:192.0.3.1"), "-");
            assert_eq!(found(&database, "::192.0.2.1"), "JP");
            assert_eq!(found(&database, "::"), "-");
        }
    }
}

#[test]
fn トンネルの_6to4_は_木に写しがあるときだけ_中の_ipv4_の国になる() {
    let networks = [("192.0.2.0", 24, "JP")];
    let plain = with_networks(Composer::new(RecordSize::Bits28), &networks);
    let inside = "2002:c000:0201::1";
    let without = CountryDatabase::open(plain.compose()).unwrap();
    assert_eq!(found(&without, inside), "-");
    let with = CountryDatabase::open(plain.with_ipv4_aliases().compose()).unwrap();
    assert_eq!(found(&with, inside), "JP");
    assert_eq!(found(&with, "2002:c000:0301::1"), "-");
}

#[test]
fn ipv4_だけの木では_ipv6_は載っていないものとする() {
    for record_size in RECORD_SIZES {
        let networks = [("192.0.2.0", 24, "JP"), ("128.0.0.0", 1, "US")];
        let composer = with_networks(Composer::new(record_size), &networks).ipv4_only();
        let database = CountryDatabase::open(composer.compose()).unwrap();
        assert_eq!(found(&database, "192.0.2.1"), "JP");
        assert_eq!(found(&database, "::ffff:192.0.2.1"), "JP");
        assert_eq!(found(&database, "192.0.3.1"), "US");
        assert_eq!(found(&database, "127.0.0.1"), "-");
        assert_eq!(found(&database, "2001:db8::1"), "-");
        assert_eq!(found(&database, "::192.0.2.1"), "-");
    }
}

#[test]
fn ipv4_の全体を_1_つの国にまとめた木も引ける() {
    for (prefix, prefix_len) in [("0.0.0.0", 0), ("::", 0), ("::", 64)] {
        let composer = Composer::new(RecordSize::Bits24);
        let bytes = with_networks(composer, &[(prefix, prefix_len, "JP")]).compose();
        let database = CountryDatabase::open(bytes).unwrap();
        assert_eq!(found(&database, "192.0.2.1"), "JP", "{prefix}/{prefix_len}");
    }
}

#[test]
fn 登録だけの国は使わない() {
    let bytes = with_networks(
        Composer::new(RecordSize::Bits28),
        &[("192.0.2.0", 25, "US")],
    )
    .only_registered_in(ip("192.0.2.128"), 25, code("JP"))
    .compose();
    let database = CountryDatabase::open(bytes).unwrap();
    assert_eq!(found(&database, "192.0.2.1"), "US");
    assert_eq!(found(&database, "192.0.2.129"), "-");
    let countries: Vec<_> = database.countries().unwrap().into_iter().collect();
    assert_eq!(countries, [code("US")]);
}

#[test]
fn 空のデータベースには何も載っていない() {
    let database = CountryDatabase::open(Composer::new(RecordSize::Bits24).compose()).unwrap();
    assert_eq!(found(&database, "192.0.2.1"), "-");
    assert_eq!(found(&database, "2001:db8::1"), "-");
    assert!(database.countries().unwrap().is_empty());
}

struct Raw<'a> {
    node_count: u32,
    tree: &'a [u8],
    separator: &'a [u8],
    data: &'a [u8],
    ip_version: u8,
}

const TEXT: u8 = 0b0100_0000;
const MAP: u8 = 0b1110_0000;
const UINT16_OF_1_BYTE: u8 = 0b1010_0001;
const JP: &[u8] = b"\xe1\x47country\xe1\x48iso_code\x42JP";

impl<'a> Raw<'a> {
    fn ipv4(node_count: u32, tree: &'a [u8], data: &'a [u8]) -> Self {
        Self {
            node_count,
            tree,
            separator: &[0; 16],
            data,
            ip_version: 4,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut metadata = vec![MAP | 5];
        for (name, value) in [
            ("record_size", 24),
            ("ip_version", self.ip_version),
            ("binary_format_major_version", 2),
            ("build_epoch", 9),
        ] {
            metadata.extend(field_name(name));
            metadata.extend([UINT16_OF_1_BYTE, value]);
        }
        metadata.extend(field_name("node_count"));
        metadata.push(0b1100_0100);
        metadata.extend(self.node_count.to_be_bytes());
        [
            self.tree,
            self.separator,
            self.data,
            b"\xab\xcd\xefMaxMind.com",
            &metadata,
        ]
        .concat()
    }

    fn open(&self) -> Result<CountryDatabase<Vec<u8>>, DatabaseError> {
        CountryDatabase::open(self.bytes())
    }

    fn lookup(&self, address: &str) -> Result<Option<CountryCode>, DatabaseError> {
        self.open()?.country(ip(address))
    }
}

fn field_name(name: &str) -> Vec<u8> {
    [&[TEXT | name.len() as u8], name.as_bytes()].concat()
}

const TO_DATA_AND_NOWHERE: &[u8] = &[0, 0, 17, 0, 0, 1];

#[test]
fn 手で並べたバイト列を読む() {
    let raw = Raw::ipv4(1, TO_DATA_AND_NOWHERE, JP);
    assert_eq!(raw.lookup("127.255.255.255"), Ok(Some(code("JP"))));
    assert_eq!(raw.lookup("128.0.0.0"), Ok(None));
    assert_eq!(raw.open().unwrap().build_epoch(), 9);
}

#[test]
fn 形の違うデータを断る() {
    let nested = |inner: &[u8]| [b"\xe1\x47country", inner].concat();
    for (data, expected) in [
        (nested(b"\xe1\x48iso_code\x42j1"), Ok(None)),
        (nested(b"\xe1\x48iso_code\x43JPN"), Ok(None)),
        (nested(b"\xe0"), Ok(None)),
        (b"\xe0".to_vec(), Ok(None)),
        (b"\x42JP".to_vec(), Err(DatabaseError::UnexpectedType)),
        (nested(b"\x42JP"), Err(DatabaseError::UnexpectedType)),
        (
            nested(b"\xe1\x48iso_code\xa1\x01"),
            Err(DatabaseError::UnexpectedType),
        ),
        (nested(b"\x20\x00"), Ok(None)),
        (b"\x20\x00".to_vec(), Err(DatabaseError::PointerToPointer)),
        (nested(b""), Err(DatabaseError::FieldOutOfRange)),
        (nested(b"\x27\xff"), Err(DatabaseError::FieldOutOfRange)),
        (
            nested(b"\xe1\x48iso_code\x42J"),
            Err(DatabaseError::FieldOutOfRange),
        ),
        (
            b"\xe1\xa1\x01\x42JP".to_vec(),
            Err(DatabaseError::MalformedField),
        ),
    ] {
        let raw = Raw::ipv4(1, TO_DATA_AND_NOWHERE, &data);
        assert_eq!(raw.lookup("1.1.1.1"), expected, "{data:?}");
        let all = raw.open().unwrap().countries();
        assert_eq!(all.map(|all| all.first().copied()), expected, "{data:?}");
    }
}

#[test]
fn 循環する木と_長すぎる木と_範囲の外を指す木を断る() {
    let loops = Raw::ipv4(1, &[0, 0, 0, 0, 0, 0], JP);
    assert_eq!(loops.lookup("1.1.1.1"), Err(DatabaseError::TreeTooDeep));

    let loops_before_ipv4 = Raw {
        ip_version: 6,
        ..Raw::ipv4(1, &[0, 0, 0, 0, 0, 0], JP)
    };
    assert_eq!(
        loops_before_ipv4.lookup("2001:db8::1"),
        Err(DatabaseError::TreeTooDeep)
    );

    for record in [2, 16, 17 + JP.len() as u8] {
        let outside = [0, 0, record, 0, 0, 1];
        let raw = Raw::ipv4(1, &outside, JP);
        assert_eq!(
            raw.lookup("1.1.1.1"),
            Err(DatabaseError::RecordOutOfRange),
            "{record}"
        );
        assert_eq!(
            raw.open().unwrap().countries(),
            Err(DatabaseError::RecordOutOfRange)
        );
    }
}

#[test]
fn 大きさを偽ったデータベースを開かない() {
    for node_count in [2, 5, 100, u32::MAX] {
        let raw = Raw::ipv4(node_count, TO_DATA_AND_NOWHERE, JP);
        let error = raw.open().unwrap_err();
        assert!(
            matches!(
                error,
                DatabaseError::TreeTooShort | DatabaseError::MissingSeparator
            ),
            "{node_count}: {error}"
        );
    }
    for separator in [&[][..], &[0; 15], &[1; 16]] {
        let raw = Raw {
            separator,
            ..Raw::ipv4(1, TO_DATA_AND_NOWHERE, JP)
        };
        assert_eq!(raw.open().unwrap_err(), DatabaseError::MissingSeparator);
    }
}

#[test]
fn メタデータの誤りを断る() {
    let good = Raw::ipv4(1, TO_DATA_AND_NOWHERE, JP).bytes();
    let changed = |from: &[u8], to: &[u8]| {
        let at = good
            .windows(from.len())
            .position(|window| window == from)
            .unwrap();
        let mut bytes = good.clone();
        bytes.splice(at..at + from.len(), to.iter().copied());
        CountryDatabase::open(bytes).map(|_| ()).unwrap_err()
    };
    assert_eq!(
        changed(b"record_size\xa1\x18", b"record_size\xa1\x19"),
        DatabaseError::RecordSize(25)
    );
    assert_eq!(
        changed(b"ip_version\xa1\x04", b"ip_version\xa1\x05"),
        DatabaseError::IpVersion(5)
    );
    assert_eq!(
        changed(b"major_version\xa1\x02", b"major_version\xa1\x03"),
        DatabaseError::FormatVersion(3)
    );
    assert_eq!(
        changed(b"build_epoch", b"build_epoqh"),
        DatabaseError::MetadataValue("build_epoch")
    );
    assert_eq!(
        changed(b"ip_version\xa1\x04", b"ip_version\x41\x04"),
        DatabaseError::MetadataValue("ip_version")
    );
    assert_eq!(
        changed(b"\x4bbuild_epoch\xa1\x09", b"\x4arecord_siz\xa1\x09"),
        DatabaseError::MetadataValue("build_epoch")
    );
    assert_eq!(
        changed(b"\x4bbuild_epoch\xa1\x09", b"\x4brecord_size\xa1\x18"),
        DatabaseError::MetadataValue("record_size")
    );
    assert_eq!(
        changed(b"MaxMind.com\xe5", b"MaxMind.com\xe6"),
        DatabaseError::FieldOutOfRange
    );
    assert_eq!(
        changed(b"MaxMind.com", b"MaxMind.org"),
        DatabaseError::MissingMetadata
    );
    assert_eq!(
        CountryDatabase::open([]).unwrap_err(),
        DatabaseError::MissingMetadata
    );
}

#[test]
fn メタデータの印がデータの中にもあれば_最後のものを使う() {
    let data = [JP, b"\xab\xcd\xefMaxMind.com\xe0"].concat();
    let raw = Raw::ipv4(1, TO_DATA_AND_NOWHERE, &data);
    assert_eq!(raw.lookup("1.1.1.1"), Ok(Some(code("JP"))));

    let mut far_from_the_end = raw.bytes();
    far_from_the_end.resize(far_from_the_end.len() + 128 * 1024, 0);
    assert_eq!(
        CountryDatabase::open(far_from_the_end).unwrap_err(),
        DatabaseError::MissingMetadata
    );
}
