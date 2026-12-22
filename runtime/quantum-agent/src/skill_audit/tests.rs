//! Parity test suite for `skill_audit` and `capabilities::contracts`.

use std::collections::HashSet;
use std::path::PathBuf;

use tempfile::TempDir;

use super::*;

#[test]
fn alias_resolution_maps_known_aliases_and_passes_unknowns() {
    let cases = [
        ("reverser", "reverse-engineering"),
        ("re", "reverse-engineering"),
        ("contracts", "smart-contracts"),
        ("cloud-native", "cloud"),
        ("ad", "active-directory"),
        ("reconnaissance", "reconnaissance"),
        ("ai-security", "ai-security"),
        ("totally-unknown", "totally-unknown"),
        ("Reverser", "reverse-engineering"),
        ("CONTRACTS", "smart-contracts"),
        ("  ad  ", "active-directory"),
    ];
    for (raw, expected) in cases {
        assert_eq!(resolve_subdomain(raw), expected, "raw={raw}");
    }
}

#[test]
fn alias_map_has_no_canonical_overlap() {
    let aliases: HashSet<&str> = SUBDOMAIN_ALIASES.iter().map(|(k, _)| *k).collect();
    let targets: HashSet<&str> = SUBDOMAIN_ALIASES.iter().map(|(_, v)| *v).collect();
    let overlap: Vec<&str> = aliases.intersection(&targets).copied().collect();
    assert!(overlap.is_empty(), "alias/canonical overlap: {overlap:?}");
}

#[test]
fn canonical_subdomains_contain_expected_and_exclude_aliases() {
    let canonical = canonical_subdomains();
    assert!(!canonical.is_empty());
    for expected in [
        "reconnaissance",
        "execution",
        "ai-security",
        "reporting",
        "analyst",
    ] {
        assert!(canonical.contains(expected), "missing {expected}");
    }
    for alias in ["reverser", "contracts", "cloud-native"] {
        assert!(
            !canonical.contains(alias),
            "alias {alias} must not be canonical"
        );
    }
}

#[test]
fn embedded_subdomains_yaml_matches_python_source_of_truth() {
    let py_yaml = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/decepticon/decepticon/skill_audit/subdomains.yaml");
    if py_yaml.exists() {
        let py_raw = std::fs::read_to_string(&py_yaml).expect("read python subdomains.yaml");
        let py_set = parse_canonical_subdomains(&py_raw).expect("parse python subdomains.yaml");
        assert_eq!(&py_set, canonical_subdomains());
    }
}

#[test]
fn path_kind_classifies_offensive_vs_non_offensive() {
    assert!(is_offensive_path("/skills/standard/recon/nmap/SKILL.md"));
    assert!(is_offensive_path(
        "packages/decepticon/decepticon/skills/standard/web/sqli/SKILL.md"
    ));
    assert!(is_offensive_path(
        "skills/plugins/custom/exploit/rce/SKILL.md"
    ));
    assert!(!is_offensive_path(
        "/skills/standard/reporting/exec-summary/SKILL.md"
    ));
    assert!(!is_offensive_path(
        "/skills/standard/analyst/triage/SKILL.md"
    ));
    assert!(!is_offensive_path(
        "skills/plugins/foo/reporting/brief/SKILL.md"
    ));
    assert!(!is_offensive_path(
        r"C:\repo\skills\standard\reporting\foo\SKILL.md"
    ));
}

#[test]
fn frontmatter_parsing_handles_valid_empty_and_malformed_inputs() {
    let valid =
        "---\nname: demo\ndescription: test\nmetadata:\n  subdomain: reconnaissance\n---\n# Body\n";
    let (map, body) = parse_frontmatter(valid).expect("valid frontmatter");
    assert_eq!(
        map.get(serde_yaml::Value::String("name".to_owned()))
            .and_then(serde_yaml::Value::as_str),
        Some("demo")
    );
    assert_eq!(body, "# Body\n");

    let empty = "---\n---\nbody\n";
    let (empty_map, empty_body) = parse_frontmatter(empty).expect("empty frontmatter");
    assert!(empty_map.is_empty());
    assert_eq!(empty_body, "body\n");

    assert!(parse_frontmatter("# no frontmatter").is_err());
    assert!(parse_frontmatter("---\n- a\n- b\n---\nbody\n").is_err());
    assert!(parse_frontmatter("---\nname: [unclosed\n---\nbody\n").is_err());
}

#[test]
fn mitre_classification_and_list_coercion() {
    assert_eq!(
        classify_mitre_id("T1190"),
        Some(MitreMatrix::EnterpriseOrMobile)
    );
    assert_eq!(
        classify_mitre_id("T1059.001"),
        Some(MitreMatrix::EnterpriseOrMobile)
    );
    assert_eq!(classify_mitre_id("T0814"), Some(MitreMatrix::Ics));
    assert_eq!(classify_mitre_id("T0814.001"), Some(MitreMatrix::Ics));
    assert_eq!(classify_mitre_id("AML.T0043"), Some(MitreMatrix::Atlas));
    assert_eq!(classify_mitre_id("AML.T0043.001"), Some(MitreMatrix::Atlas));
    assert_eq!(classify_mitre_id("TA0001"), None);
    assert_eq!(classify_mitre_id("not-an-id"), None);
    assert_eq!(classify_mitre_id(""), None);

    let csv = serde_yaml::Value::String("T1190, T1059.001 , ".to_owned());
    assert_eq!(coerce_mitre_list(Some(&csv)), vec!["T1190", "T1059.001"]);
    assert!(coerce_mitre_list(None).is_empty());
}

#[test]
fn validation_rules_cover_all_per_file_checks() {
    let clean = "---\nname: nmap\ndescription: Port scanning\nmetadata:\n  subdomain: reconnaissance\n  when_to_use: Discovering open ports\n  mitre_attack:\n    - T1046\n---\nbody\n";
    assert!(validate_skill_file("/skills/standard/recon/nmap/SKILL.md", clean).is_empty());

    let missing_sub = "---\nname: x\ndescription: x\nmetadata:\n  when_to_use: x\n  mitre_attack: [T1190]\n---\nbody\n";
    let ids: Vec<RuleId> = validate_skill_file("/skills/standard/recon/x/SKILL.md", missing_sub)
        .into_iter()
        .map(|v| v.rule_id)
        .collect();
    assert!(ids.contains(&RuleId::MissingRequired));

    let bad_sub = "---\nname: x\ndescription: x\nmetadata:\n  subdomain: not-a-real-phase\n  when_to_use: x\n  mitre_attack: [T1190]\n---\nbody\n";
    let ids: Vec<RuleId> = validate_skill_file("/skills/standard/recon/x/SKILL.md", bad_sub)
        .into_iter()
        .map(|v| v.rule_id)
        .collect();
    assert!(ids.contains(&RuleId::BadSubdomain));

    let aliased_sub = "---\nname: x\ndescription: x\nmetadata:\n  subdomain: reverser\n  when_to_use: x\n  mitre_attack: [T1190]\n---\nbody\n";
    let ids: Vec<RuleId> = validate_skill_file(
        "/skills/standard/reverse-engineering/x/SKILL.md",
        aliased_sub,
    )
    .into_iter()
    .map(|v| v.rule_id)
    .collect();
    assert!(!ids.contains(&RuleId::BadSubdomain));

    let bad_mitre = "---\nname: x\ndescription: x\nmetadata:\n  subdomain: reconnaissance\n  when_to_use: x\n  mitre_attack: [INVALID-123]\n---\nbody\n";
    let ids: Vec<RuleId> = validate_skill_file("/skills/standard/recon/x/SKILL.md", bad_mitre)
        .into_iter()
        .map(|v| v.rule_id)
        .collect();
    assert!(ids.contains(&RuleId::BadMitreFormat));

    let no_attr = "---\nname: x\ndescription: x\nmetadata:\n  subdomain: reconnaissance\n  when_to_use: x\n---\nbody\n";
    let off_ids: Vec<RuleId> = validate_skill_file("/skills/standard/recon/x/SKILL.md", no_attr)
        .into_iter()
        .map(|v| v.rule_id)
        .collect();
    assert!(off_ids.contains(&RuleId::NoAttribution));

    // Reporting skills are exempt from attribution rule.
    let rep_ids: Vec<RuleId> =
        validate_skill_file("/skills/standard/reporting/x/SKILL.md", no_attr)
            .into_iter()
            .map(|v| v.rule_id)
            .collect();
    assert!(!rep_ids.contains(&RuleId::NoAttribution));
}

#[test]
fn capability_contract_validation_and_discovery() {
    let malformed = "---\nname: malformed-contract\ndescription: test skill\nmetadata:\n  subdomain: smart-contracts\n  when_to_use: test\n  upstream_ref: test fixture\n  capability_contract: not-a-mapping\n---\nbody\n";
    let violations = validate_skill_file("/skills/standard/contracts/test/SKILL.md", malformed);
    assert_eq!(
        violations.iter().map(|v| v.rule_id).collect::<Vec<_>>(),
        vec![RuleId::BadCapabilityContract]
    );

    let extra_and_missing = "---\nname: bad\ndescription: test\nmetadata:\n  subdomain: smart-contracts\n  when_to_use: test\n  upstream_ref: fixture\n  capability_contract:\n    lane: web3\n    scope: isolated-lab\n    environment: [anvil]\n    required_tools: [forge, slither]\n    evidence: [poc-test]\n    verification: forge test\n    scorecard: [validated-rate]\n    surprise: unsupported\n---\nbody\n";
    let violations =
        validate_skill_file("/skills/standard/contracts/bad/SKILL.md", extra_and_missing);
    assert!(
        violations
            .iter()
            .any(|v| v.detail.contains("negative_control"))
    );
    assert!(violations.iter().any(|v| v.detail.contains("surprise")));

    let dir = TempDir::new().expect("tempdir");
    let web3 = dir.path().join("standard/contracts/web3");
    std::fs::create_dir_all(&web3).expect("mkdir");
    std::fs::write(
        web3.join("SKILL.md"),
        "---\nname: web3-contract\ndescription: test\nmetadata:\n  subdomain: smart-contracts\n  when_to_use: test\n  capability_contract:\n    lane: web3\n    scope: isolated-lab\n    environment: [anvil]\n    required_tools: [forge]\n    evidence: [poc-test]\n    verification: forge test\n    negative_control: forge test --match-test baseline\n    scorecard: [validated-rate]\n---\nbody\n",
    )
    .expect("write");

    let (contracts, issues) = discover_contracts(dir.path());
    assert!(issues.is_empty(), "unexpected issues: {issues:?}");
    assert_eq!(contracts.len(), 1);
    assert_eq!(contracts[0].skill_name, "web3-contract");
    assert_eq!(contracts[0].contract.lane, CapabilityLane::Web3);
}

#[test]
fn corpus_scanner_detects_duplicate_names_and_formats_report() {
    let dir = TempDir::new().expect("tempdir");
    let a = dir.path().join("standard/recon/a");
    let b = dir.path().join("standard/recon/b");
    std::fs::create_dir_all(&a).expect("mkdir a");
    std::fs::create_dir_all(&b).expect("mkdir b");

    let doc = "---\nname: dup-skill\ndescription: desc\nmetadata:\n  subdomain: reconnaissance\n  when_to_use: testing\n  mitre_attack: [T1046]\n---\nbody\n";
    std::fs::write(a.join("SKILL.md"), doc).expect("write a");
    std::fs::write(b.join("SKILL.md"), doc).expect("write b");

    let report = scan_corpus(dir.path());
    assert_eq!(report.files_scanned, 2);
    assert_eq!(
        report
            .violations
            .iter()
            .filter(|v| v.rule_id == RuleId::DuplicateName)
            .count(),
        2
    );

    let formatted = format_report(&report);
    assert!(formatted.contains("R-duplicate-name"));
    assert!(formatted.ends_with("-- 2 files scanned, 2 violations"));
}

#[test]
fn shipped_specialist_contracts_cover_every_supported_lane() {
    let skills_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/decepticon/decepticon/skills");
    if !skills_root.exists() {
        return;
    }

    let (contracts, issues) = discover_contracts(&skills_root);
    assert!(
        issues.is_empty(),
        "contract issues in shipped corpus: {issues:?}"
    );

    let lanes: HashSet<CapabilityLane> = contracts.iter().map(|c| c.contract.lane).collect();
    let expected: HashSet<CapabilityLane> = [
        CapabilityLane::Web,
        CapabilityLane::Web3,
        CapabilityLane::ReverseEngineering,
        CapabilityLane::ActiveDirectory,
        CapabilityLane::WindowsInternals,
        CapabilityLane::GameSecurity,
    ]
    .into_iter()
    .collect();
    assert_eq!(lanes, expected);
}
