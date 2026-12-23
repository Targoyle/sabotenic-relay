use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_geoip::{CountryCode, CountryDatabase};

const COUNTRIES: [&str; 5] = ["JP", "US", "DE", "FR", "KR"];

#[derive(Debug, Clone, Copy)]
struct Network {
    address: IpAddr,
    prefix_len: u32,
    country: CountryCode,
}

impl Network {
    fn holds(&self, address: IpAddr) -> bool {
        let shifted = |bits: u128, width: u32| bits.checked_shr(width - self.prefix_len);
        match (self.address, address) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                shifted(network.to_bits().into(), 32) == shifted(address.to_bits().into(), 32)
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                shifted(network.to_bits(), 128) == shifted(address.to_bits(), 128)
            }
            _ => false,
        }
    }
}

fn expected(networks: &[Network], address: IpAddr) -> Option<CountryCode> {
    networks
        .iter()
        .filter(|network| network.holds(address.to_canonical()))
        .max_by_key(|network| network.prefix_len)
        .map(|network| network.country)
}

fn record_size() -> impl Strategy<Value = RecordSize> {
    prop_oneof![
        Just(RecordSize::Bits24),
        Just(RecordSize::Bits28),
        Just(RecordSize::Bits32),
    ]
}

fn country() -> impl Strategy<Value = CountryCode> {
    (0..COUNTRIES.len())
        .prop_map(|index| CountryCode::from_letters(COUNTRIES[index].as_bytes()).unwrap())
}

fn ipv4() -> impl Strategy<Value = IpAddr> {
    let crowded = (0..8u32).prop_map(|low| 0xc000_0200 | low);
    prop_oneof![crowded, any::<u32>()].prop_map(|bits| Ipv4Addr::from_bits(bits).into())
}

fn ipv6() -> impl Strategy<Value = IpAddr> {
    const DOCUMENTATION: u128 = 0x2001_0db8 << 96;
    let crowded = (0..8u128).prop_map(|low| DOCUMENTATION | low);
    let scattered = any::<u128>().prop_map(|bits| 1 << 127 | bits);
    prop_oneof![crowded, scattered].prop_map(|bits| Ipv6Addr::from_bits(bits).into())
}

fn ipv4_network() -> impl Strategy<Value = Network> {
    (ipv4(), 0..=32u32, country()).prop_map(|(address, prefix_len, country)| Network {
        address,
        prefix_len,
        country,
    })
}

fn ipv6_network() -> impl Strategy<Value = Network> {
    (ipv6(), 17..=128u32, country()).prop_map(|(address, prefix_len, country)| Network {
        address,
        prefix_len,
        country,
    })
}

fn composer(record_size: RecordSize, networks: &[Network]) -> Composer {
    networks
        .iter()
        .fold(Composer::new(record_size), |composer, network| {
            composer.country(network.address, network.prefix_len, network.country)
        })
}

fn read_everything(bytes: &[u8], addresses: &[IpAddr]) -> bool {
    let Ok(database) = CountryDatabase::open(bytes) else {
        return false;
    };
    for address in addresses {
        let _ = database.country(*address);
    }
    let _ = database.countries();
    true
}

proptest! {
    #[test]
    fn 構築したデータベースで引いた国は元の対応表と一致する(
        record_size in record_size(),
        has_aliases in any::<bool>(),
        networks in vec(prop_oneof![ipv4_network(), ipv6_network()], 0..40),
        others in vec(prop_oneof![ipv4(), ipv6()], 0..40),
    ) {
        let plain = composer(record_size, &networks);
        let composer = if has_aliases { plain.with_ipv4_aliases() } else { plain };
        let database = CountryDatabase::open(composer.compose()).unwrap();
        let known = database.countries().unwrap();
        for address in networks.iter().map(|network| network.address).chain(others) {
            let country = database.country(address).unwrap();
            prop_assert_eq!(country, expected(&networks, address), "{}", address);
            prop_assert!(country.is_none_or(|country| known.contains(&country)));
            if let IpAddr::V4(address) = address {
                let mapped = database.country(address.to_ipv6_mapped().into()).unwrap();
                prop_assert_eq!(mapped, country);
            }
        }
    }

    #[test]
    fn ipv4_のみの木でも元の対応表と一致する(
        record_size in record_size(),
        networks in vec(ipv4_network(), 0..40),
        others in vec(ipv4(), 0..40),
    ) {
        let bytes = composer(record_size, &networks).ipv4_only().compose();
        let database = CountryDatabase::open(bytes).unwrap();
        for address in networks.iter().map(|network| network.address).chain(others) {
            prop_assert_eq!(
                database.country(address).unwrap(),
                expected(&networks, address),
                "{}",
                address
            );
        }
    }

    #[test]
    fn 任意のバイト列を開いてもパニックしない(
        bytes in vec(any::<u8>(), 0..600),
        has_marker in any::<bool>(),
        metadata in vec(any::<u8>(), 0..100),
        addresses in vec(prop_oneof![ipv4(), ipv6()], 1..5),
    ) {
        let mut bytes = bytes;
        if has_marker {
            bytes.extend(b"\xab\xcd\xefMaxMind.com");
            bytes.extend(metadata);
        }
        read_everything(&bytes, &addresses);
    }

    #[test]
    fn 有効なメタデータの前に任意のバイトがあってもパニックしない(
        record_size in record_size(),
        networks in vec(prop_oneof![ipv4_network(), ipv6_network()], 1..6),
        noise in vec(any::<u8>(), 1..600),
        keeps_separator in any::<bool>(),
        addresses in vec(prop_oneof![ipv4(), ipv6()], 1..5),
    ) {
        let mut bytes = composer(record_size, &networks).compose();
        let body_len = bytes
            .windows(14)
            .rposition(|window| window == b"\xab\xcd\xefMaxMind.com")
            .unwrap();
        let separator = (0..body_len)
            .find(|start| bytes[*start..].starts_with(&[0; 16]))
            .unwrap();
        for (index, noise) in (0..body_len).zip(noise.iter().cycle()) {
            if !keeps_separator || !(separator..separator + 16).contains(&index) {
                bytes[index] = *noise;
            }
        }
        read_everything(&bytes, &addresses);
    }

    #[test]
    fn 有効なデータベースの一部を書き換えたり切り詰めたりしてもパニックしない(
        record_size in record_size(),
        networks in vec(prop_oneof![ipv4_network(), ipv6_network()], 1..20),
        changes in vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        cut in any::<prop::sample::Index>(),
        is_cut in any::<bool>(),
        others in vec(prop_oneof![ipv4(), ipv6()], 0..5),
    ) {
        let mut bytes = composer(record_size, &networks).compose();
        for (index, value) in changes {
            let index = index.index(bytes.len());
            bytes[index] = value;
        }
        if is_cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        let addresses: Vec<_> =
            networks.iter().map(|network| network.address).chain(others).collect();
        read_everything(&bytes, &addresses);
    }
}
