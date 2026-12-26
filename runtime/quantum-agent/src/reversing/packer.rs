//! Packer detection from entropy and known signatures.

use regex::bytes::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const SIGNATURES: &[(&str, &str)] = &[
    ("UPX!", "UPX"),
    ("UPX0", "UPX"),
    ("UPX1", "UPX"),
    ("UPX2", "UPX"),
    (".aspack", "ASPack"),
    (".adata", "ASPack"),
    ("PEBundle", "PEBundle"),
    (".petite", "Petite"),
    (".Themida", "Themida"),
    (".vmp0", "VMProtect"),
    (".vmp1", "VMProtect"),
    (".enigma1", "Enigma Protector"),
    (".enigma2", "Enigma Protector"),
    (".MPRESS1", "MPRESS"),
    (".MPRESS2", "MPRESS"),
    ("ByDwing", "ASPack"),
    (".mew", "MEW"),
    ("NSPack", "NsPack"),
    ("PECompact2", "PECompact"),
    ("Y0da", "Yoda's Protector"),
];

#[derive(Clone, Debug)]
pub(crate) struct PackerVerdict {
    pub(crate) likely_packed: bool,
    pub(crate) entropy: f64,
    pub(crate) packer: Option<&'static str>,
    pub(crate) signatures: Vec<&'static str>,
    pub(crate) notes: Vec<String>,
}

impl PackerVerdict {
    /// Python `round(entropy, 3)`.
    pub(crate) fn rounded_entropy(&self) -> f64 {
        format!("{:.3}", self.entropy)
            .parse()
            .unwrap_or(self.entropy)
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "likely_packed": self.likely_packed,
            "entropy": self.rounded_entropy(),
            "packer": self.packer,
            "signatures": self.signatures,
            "notes": self.notes,
        })
    }
}

/// Bits per byte, summed in order of first appearance as Python's `Counter`
/// does, so rounding agrees.
fn shannon_entropy(data: &[u8]) -> f64 {
    let mut counts = [0usize; 256];
    let mut order = Vec::new();
    for byte in data {
        let count = &mut counts[usize::from(*byte)];
        if *count == 0 {
            order.push(*byte);
        }
        *count += 1;
    }
    let length = data.len() as f64;
    let mut entropy = 0.0;
    for byte in order {
        let share = counts[usize::from(byte)] as f64 / length;
        entropy -= share * share.log2();
    }
    entropy
}

static MATCHERS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    SIGNATURES
        .iter()
        .map(|(signature, name)| {
            let pattern = regex::escape(signature);
            (Regex::new(&pattern).expect("escaped signature"), *name)
        })
        .collect()
});

pub(crate) fn detect_packer(blob: &[u8]) -> PackerVerdict {
    if blob.is_empty() {
        return PackerVerdict {
            likely_packed: false,
            entropy: 0.0,
            packer: None,
            signatures: Vec::new(),
            notes: vec!["empty file".into()],
        };
    }
    let entropy = shannon_entropy(blob);
    let signatures: Vec<_> = MATCHERS
        .iter()
        .filter(|(matcher, _)| matcher.is_match(blob))
        .map(|(_, name)| *name)
        .collect();
    let packer = signatures.first().copied();
    let mut notes = Vec::new();
    if entropy > 7.5 && packer.is_none() {
        notes.push(format!("entropy {entropy:.2} is very high — compressed or encrypted, but no signature. Consider custom packer."));
    } else if entropy < 4.0 {
        notes.push(format!(
            "entropy {entropy:.2} is low — likely unpacked or text-heavy."
        ));
    }
    PackerVerdict {
        likely_packed: entropy > 7.0 || packer.is_some(),
        entropy,
        packer,
        signatures,
        notes,
    }
}
