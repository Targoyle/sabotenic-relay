use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    Histogram,
}

type Labels = Vec<(String, String)>;

#[derive(Debug)]
struct Family {
    kind: Kind,
    samples: Vec<(String, Labels, f64)>,
}

#[derive(Debug)]
pub struct Page {
    families: BTreeMap<String, Family>,
}

impl Page {
    pub fn parse(text: &str) -> Self {
        assert!(text.ends_with('\n'), "最後の行も改行で終わるはず");
        let mut families = BTreeMap::new();
        let mut described = None;
        let mut current: Option<String> = None;
        for line in text.lines() {
            if let Some(help) = line.strip_prefix("# HELP ") {
                let (name, text) = help.split_once(' ').unwrap();
                assert!(!text.is_empty() && !text.contains('\\'), "{line}");
                described = Some(name.to_owned());
            } else if let Some(described_type) = line.strip_prefix("# TYPE ") {
                let (name, kind) = described_type.split_once(' ').unwrap();
                assert_eq!(described.take().as_deref(), Some(name), "{line}");
                assert!(is_metric_name(name), "{line}");
                let family = Family {
                    kind: kind_of(kind),
                    samples: Vec::new(),
                };
                assert!(families.insert(name.to_owned(), family).is_none(), "{line}");
                current = Some(name.to_owned());
            } else {
                let family = current.as_ref().and_then(|name| families.get_mut(name));
                family.unwrap().samples.push(parse_sample(line));
            }
        }
        let page = Self { families };
        page.check();
        page
    }

    fn check(&self) {
        for (name, family) in &self.families {
            assert!(!family.samples.is_empty(), "{name}");
            let mut seen = BTreeSet::new();
            for (sample, labels, value) in &family.samples {
                assert!(seen.insert((sample, labels)), "重複: {sample}{labels:?}");
                assert!(value.is_finite() && *value >= 0.0, "{sample}: {value}");
            }
            match family.kind {
                Kind::Histogram => check_histogram(name, family),
                Kind::Counter => assert!(name.ends_with("_total"), "{name}"),
                Kind::Gauge => assert!(!name.ends_with("_total"), "{name}"),
            }
            if family.kind != Kind::Histogram {
                assert!(family.samples.iter().all(|(sample, ..)| sample == name));
            }
        }
    }

    pub fn kinds(&self) -> BTreeMap<&str, Kind> {
        let families = self.families.iter();
        families.map(|(name, f)| (name.as_str(), f.kind)).collect()
    }

    pub fn label_values(&self) -> BTreeSet<&str> {
        let families = self.families.values();
        families
            .flat_map(|family| &family.samples)
            .flat_map(|(_, labels, _)| labels)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    pub fn value(&self, name: &str) -> f64 {
        self.sample(name, None)
    }

    pub fn labeled(&self, name: &str, label: &str) -> f64 {
        self.sample(name, Some(label))
    }

    pub fn sum(&self, name: &str) -> f64 {
        let samples = &self.families[name].samples;
        samples.iter().map(|(_, _, value)| value).sum()
    }

    fn sample(&self, name: &str, label: Option<&str>) -> f64 {
        let mut samples = self.families.values().flat_map(|family| &family.samples);
        let found = samples.find(|(sample, labels, _)| {
            sample == name && labels.first().map(|(_, value)| value.as_str()) == label
        });
        found.unwrap_or_else(|| panic!("{name} {label:?} が無い")).2
    }
}

fn kind_of(name: &str) -> Kind {
    match name {
        "counter" => Kind::Counter,
        "gauge" => Kind::Gauge,
        "histogram" => Kind::Histogram,
        other => panic!("知らない型: {other}"),
    }
}

fn is_metric_name(name: &str) -> bool {
    let mut letters = name.bytes();
    letters.next().is_some_and(|b| b.is_ascii_alphabetic())
        && letters.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_sample(line: &str) -> (String, Labels, f64) {
    let (series, value) = line.rsplit_once(' ').unwrap();
    let value = value.parse().unwrap_or_else(|_| panic!("{line}"));
    let (name, labels) = match series.split_once('{') {
        Some((name, labels)) => (name, parse_labels(labels.strip_suffix('}').unwrap())),
        None => (series, Vec::new()),
    };
    assert!(is_metric_name(name), "{line}");
    (name.to_owned(), labels, value)
}

fn parse_labels(text: &str) -> Labels {
    text.split(',')
        .map(|label| {
            let (key, quoted) = label.split_once('=').unwrap();
            assert!(is_metric_name(key), "{text}");
            let value = quoted.strip_prefix('"').unwrap().strip_suffix('"').unwrap();
            assert!(!value.contains(['"', '\\']), "{text}");
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

fn check_histogram(name: &str, family: &Family) {
    let bucket = format!("{name}_bucket");
    let (buckets, rest): (Vec<_>, Vec<_>) = family
        .samples
        .iter()
        .partition(|(sample, ..)| *sample == bucket);
    let bounds: Vec<f64> = buckets
        .iter()
        .map(|(_, labels, _)| match labels.as_slice() {
            [(key, bound)] if key == "le" => bound.parse().unwrap(),
            other => panic!("le だけを持つはず: {other:?}"),
        })
        .collect();
    assert!(bounds.windows(2).all(|pair| pair[0] < pair[1]), "{name}");
    assert_eq!(bounds.last(), Some(&f64::INFINITY), "{name}");
    let counts: Vec<f64> = buckets.iter().map(|(.., count)| *count).collect();
    assert!(counts.is_sorted(), "{name}: {counts:?}");
    let names: Vec<&str> = rest.iter().map(|(sample, ..)| sample.as_str()).collect();
    assert_eq!(names, [format!("{name}_sum"), format!("{name}_count")]);
    assert_eq!(counts.last(), rest.last().map(|(.., count)| count));
}
