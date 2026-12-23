use std::collections::HashMap;
use std::net::IpAddr;

use crate::country::CountryCode;
pub use crate::tree::RecordSize;

const REGISTERED_ELSEWHERE: &str = "QQ";
const IPV4_MAPPED: (u128, u32) = (0xffff << 32, 96);
const SIX_TO_FOUR: (u128, u32) = (0x2002 << 112, 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Entry {
    Country(CountryCode),
    OnlyRegisteredIn(CountryCode),
}

#[derive(Debug, Clone, Copy)]
struct Network {
    address: IpAddr,
    prefix_len: u32,
    entry: Entry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    Nothing,
    Node(usize),
    Data(usize),
}

#[derive(Debug, Clone)]
pub struct Composer {
    record_size: RecordSize,
    is_ipv4_only: bool,
    has_ipv4_aliases: bool,
    networks: Vec<Network>,
}

impl Composer {
    pub fn new(record_size: RecordSize) -> Self {
        Self {
            record_size,
            is_ipv4_only: false,
            has_ipv4_aliases: false,
            networks: Vec::new(),
        }
    }

    pub fn ipv4_only(mut self) -> Self {
        self.is_ipv4_only = true;
        self
    }

    pub fn with_ipv4_aliases(mut self) -> Self {
        self.has_ipv4_aliases = true;
        self
    }

    pub fn country(self, address: IpAddr, prefix_len: u32, country: CountryCode) -> Self {
        self.network(address, prefix_len, Entry::Country(country))
    }

    pub fn only_registered_in(
        self,
        address: IpAddr,
        prefix_len: u32,
        country: CountryCode,
    ) -> Self {
        self.network(address, prefix_len, Entry::OnlyRegisteredIn(country))
    }

    fn network(mut self, address: IpAddr, prefix_len: u32, entry: Entry) -> Self {
        self.networks.push(Network {
            address,
            prefix_len,
            entry,
        });
        self
    }

    pub fn compose(&self) -> Vec<u8> {
        let mut networks = self.networks.clone();
        networks.sort_by_key(|network| network.prefix_len + self.bits_before(network.address));
        let mut data = DataWriter::default();
        let mut offsets = HashMap::new();
        let mut nodes = vec![[Link::Nothing; 2]];
        for network in networks {
            let offset = *offsets
                .entry(network.entry)
                .or_insert_with(|| data.record(network.entry));
            let (prefix, len) = self.place(network);
            attach(&mut nodes, prefix, len, Link::Data(offset));
        }
        if self.has_ipv4_aliases && !self.is_ipv4_only {
            let ipv4_root = link_at(&nodes, 0, 96);
            for (prefix, len) in [IPV4_MAPPED, SIX_TO_FOUR] {
                attach(&mut nodes, prefix, len, ipv4_root);
            }
        }

        let mut database = self.write_tree(&nodes);
        database.extend([0; 16]);
        database.extend(data.bytes);
        database.extend(b"\xab\xcd\xefMaxMind.com");
        database.extend(self.metadata(nodes.len()));
        database
    }

    fn bits_before(&self, address: IpAddr) -> u32 {
        match address {
            IpAddr::V4(_) if !self.is_ipv4_only => 96,
            _ => 0,
        }
    }

    fn place(&self, network: Network) -> (u128, u32) {
        let bits_before = self.bits_before(network.address);
        let address = match network.address {
            IpAddr::V4(address) => u128::from(address.to_bits()) << (96 - bits_before),
            IpAddr::V6(address) => {
                assert!(
                    !self.is_ipv4_only,
                    "an IPv6 network does not fit in an IPv4-only tree"
                );
                address.to_bits()
            }
        };
        (address, bits_before + network.prefix_len)
    }

    fn write_tree(&self, nodes: &[[Link; 2]]) -> Vec<u8> {
        let mut tree = Vec::new();
        for node in nodes {
            let [left, right] = node.map(|link| {
                let value = match link {
                    Link::Nothing => nodes.len(),
                    Link::Node(node) => node,
                    Link::Data(offset) => nodes.len() + 16 + offset,
                };
                u32::try_from(value).unwrap().to_be_bytes()
            });
            match self.record_size {
                RecordSize::Bits24 => {
                    assert_eq!((left[0], right[0]), (0, 0), "value does not fit in 24 bits");
                    tree.extend(&left[1..]);
                    tree.extend(&right[1..]);
                }
                RecordSize::Bits28 => {
                    assert!(
                        left[0] < 16 && right[0] < 16,
                        "value does not fit in 28 bits"
                    );
                    tree.extend(&left[1..]);
                    tree.push(left[0] << 4 | right[0]);
                    tree.extend(&right[1..]);
                }
                RecordSize::Bits32 => {
                    tree.extend(left);
                    tree.extend(right);
                }
            }
        }
        tree
    }

    fn metadata(&self, node_count: usize) -> Vec<u8> {
        let mut metadata = DataWriter::default();
        let record_bits = match self.record_size {
            RecordSize::Bits24 => 24,
            RecordSize::Bits28 => 28,
            RecordSize::Bits32 => 32,
        };
        metadata.control(7, 9);
        metadata.text("binary_format_major_version");
        metadata.unsigned(5, 2);
        metadata.text("binary_format_minor_version");
        metadata.unsigned(5, 0);
        metadata.text("build_epoch");
        metadata.unsigned(9, 1_700_000_000);
        metadata.text("database_type");
        metadata.text("sabotenic-test-country");
        metadata.text("description");
        metadata.control(7, 1);
        metadata.text("en");
        metadata.text("sabotenic test database");
        metadata.text("ip_version");
        metadata.unsigned(5, if self.is_ipv4_only { 4 } else { 6 });
        metadata.text("languages");
        metadata.control(11, 1);
        metadata.text("en");
        metadata.text("node_count");
        metadata.unsigned(6, node_count as u64);
        metadata.text("record_size");
        metadata.unsigned(5, record_bits);
        metadata.bytes
    }
}

fn attach(nodes: &mut Vec<[Link; 2]>, prefix: u128, len: u32, link: Link) {
    if len == 0 {
        nodes[0] = [link; 2];
        return;
    }
    let mut node = 0;
    for depth in 0..len {
        let side = usize::from((prefix >> (127 - depth)) & 1 == 1);
        if depth + 1 == len {
            nodes[node][side] = link;
            return;
        }
        node = match nodes[node][side] {
            Link::Node(next) => next,
            leaf => {
                nodes.push([leaf; 2]);
                nodes[node][side] = Link::Node(nodes.len() - 1);
                nodes.len() - 1
            }
        };
    }
}

fn link_at(nodes: &[[Link; 2]], prefix: u128, len: u32) -> Link {
    let mut link = Link::Node(0);
    for depth in 0..len {
        let Link::Node(node) = link else {
            break;
        };
        link = nodes[node][usize::from((prefix >> (127 - depth)) & 1 == 1)];
    }
    link
}

#[derive(Debug, Default)]
struct DataWriter {
    bytes: Vec<u8>,
    texts: HashMap<String, usize>,
}

impl DataWriter {
    fn control(&mut self, kind: u8, size: usize) {
        let (size_bits, more) = match size {
            0..=28 => (size, vec![]),
            29..=284 => (29, vec![size - 29]),
            285..=65_820 => (30, vec![(size - 285) >> 8, (size - 285) & 0xff]),
            _ => panic!("too large for a test database: {size}"),
        };
        if kind < 8 {
            self.bytes.push(kind << 5 | size_bits as u8);
        } else {
            self.bytes.extend([size_bits as u8, kind - 7]);
        }
        self.bytes.extend(more.into_iter().map(|byte| byte as u8));
    }

    fn unsigned(&mut self, kind: u8, value: u64) {
        let bytes = value.to_be_bytes();
        let used = &bytes[value.leading_zeros() as usize / 8..];
        self.control(kind, used.len());
        self.bytes.extend(used);
    }

    fn pointer(&mut self, target: usize) {
        match target {
            0..2048 => {
                let [.., high, low] = target.to_be_bytes();
                self.bytes.extend([0b0010_0000 | high, low]);
            }
            2048..526_336 => {
                let [.., high, middle, low] = (target - 2048).to_be_bytes();
                self.bytes.extend([0b0010_1000 | high, middle, low]);
            }
            _ => {
                let target = u32::try_from(target).unwrap();
                self.bytes.push(0b0011_1000);
                self.bytes.extend(target.to_be_bytes());
            }
        }
    }

    fn text(&mut self, text: &str) {
        if let Some(&written_at) = self.texts.get(text) {
            return self.pointer(written_at);
        }
        self.texts.insert(text.to_owned(), self.bytes.len());
        self.control(2, text.len());
        self.bytes.extend(text.as_bytes());
    }

    fn place(&mut self, geoname_id: u64, code_name: &str, code: &str) {
        self.control(7, 3);
        self.text("geoname_id");
        self.unsigned(6, geoname_id);
        self.text(code_name);
        self.text(code);
        self.text("names");
        self.control(7, 2);
        for language in ["en", "ja"] {
            self.text(language);
            self.text(&format!("{code} ({language})"));
        }
    }

    fn record(&mut self, entry: Entry) -> usize {
        let (country, registered_country) = match entry {
            Entry::Country(country) => (Some(country), REGISTERED_ELSEWHERE.to_owned()),
            Entry::OnlyRegisteredIn(country) => (None, country.to_string()),
        };
        let country_at = country.map(|country| {
            let at = self.bytes.len();
            self.place(1, "iso_code", country.as_str());
            at
        });
        let at = self.bytes.len();
        self.control(7, 2 + usize::from(country_at.is_some()));
        self.text("continent");
        self.place(2, "code", "AS");
        self.text("registered_country");
        self.place(3, "iso_code", &registered_country);
        if let Some(country_at) = country_at {
            self.text("country");
            self.pointer(country_at);
        }
        at
    }
}
