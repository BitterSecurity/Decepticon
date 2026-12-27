//! `fixtures/model_catalog_cases.json` holds what `model-catalog/generate.py`
//! did with synthetic documents. The other tests repeat `test_catalog.py`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::python_json::{dumps_ascii, loads};

const RECORDED: &str = include_str!("../../fixtures/model_catalog_cases.json");

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn recorded(name: &str) -> Vec<Value> {
    let mut recorded = loads(RECORDED).unwrap();
    serde_json::from_value(recorded[name].take()).unwrap()
}

fn store(root: &Path, name: &str, document: &Value) {
    let folder = root.join("model-catalog");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(name), dumps_ascii(document)).unwrap();
}

fn load(root: &Path, name: &str) -> Value {
    loads(&fs::read_to_string(root.join(name)).unwrap()).unwrap()
}

/// A copy of the repository's catalog and overlay.
fn copied() -> TempDir {
    let copy = TempDir::new().unwrap();
    for name in ["model-catalog/catalog.json", "model-catalog/overlay.json"] {
        let folder = copy.path().join("model-catalog");
        fs::create_dir_all(folder).unwrap();
        fs::copy(repository().join(name), copy.path().join(name)).unwrap();
    }
    copy
}

fn lock_for(root: &Path) -> Value {
    let catalog = fs::read(root.join("model-catalog/catalog.json")).unwrap();
    json!({
        "repository": "https://github.com/BitterSecurity/Decepticon.git",
        "commit": "0".repeat(40),
        "sha256": format!("{:x}", Sha256::digest(catalog)),
        "path": "model-catalog/catalog.json",
    })
}

fn routes(root: &Path) -> Vec<Value> {
    let yaml = fs::read_to_string(root.join("config/litellm.yaml")).unwrap();
    let yaml: Value = serde_yaml::from_str(&yaml).unwrap();
    let optional = load(root, "config/litellm_prod_catalog.json");
    let mut routes = yaml["model_list"].as_array().unwrap().clone();
    routes.extend(optional["routes"].as_array().unwrap().clone());
    routes
}

fn names(routes: &[Value]) -> Vec<&str> {
    let names = routes.iter().map(|route| &route["model_name"]);
    names.map(|name| name.as_str().unwrap()).collect()
}

#[test]
fn the_committed_outputs_are_reproduced_byte_for_byte() {
    let line = generate(&repository(), true).unwrap();
    assert!(line.starts_with("oss: "), "{line}");
    assert!(line.ends_with(" public models, 4 outputs; clean"), "{line}");
    let copy = copied();
    generate(copy.path(), false).unwrap();
    for name in [
        "config/litellm.yaml",
        "config/litellm_prod_catalog.json",
        "clients/cli/src/commands/currentProdModels.ts",
        "clients/cli/src/commands/configuredModelRoutes.ts",
    ] {
        let expected = fs::read(repository().join(name)).unwrap();
        assert!(
            fs::read(copy.path().join(name)).unwrap() == expected,
            "{name}"
        );
    }
}

/// The files below `folder` except the sources.
fn written(root: &Path, folder: &Path, files: &mut BTreeMap<String, Value>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().to_str().unwrap();
        if path.is_file() {
            files.insert(name.into(), json!(fs::read_to_string(&path).unwrap()));
        } else if name != "model-catalog" {
            written(root, &path, files);
        }
    }
}

#[test]
fn synthetic_documents_give_the_recorded_files() {
    for case in recorded("cases") {
        let name = &case["name"];
        let root = TempDir::new().unwrap();
        store(root.path(), "catalog.json", &case["catalog"]);
        store(root.path(), "overlay.json", &case["overlay"]);
        let lock = lock_for(root.path());
        store(root.path(), "upstream.lock.json", &lock);
        let result = generate(root.path(), false);
        let mut files = BTreeMap::new();
        written(root.path(), root.path(), &mut files);
        match result {
            Ok(line) => {
                assert_eq!(line + "\n", case["stdout"], "{name}");
                assert_eq!(json!(files), case["files"], "{name}");
            }
            Err(failure) => {
                assert_eq!(failure.kind, case["error"], "{name}: {failure}");
                if failure.kind == "KeyError" {
                    assert_eq!(failure.message, case["message"], "{name}");
                }
                assert!(files.is_empty(), "{name}");
            }
        }
    }
}

#[test]
fn malformed_documents_have_the_recorded_issues() {
    for case in recorded("validation") {
        let document = &case["document"];
        let result = match case["kind"].as_str().unwrap() {
            "Catalog" => Catalog::new(document).map(drop),
            "Overlay" => Overlay::new(document).map(drop),
            _ => pinned_sha256(document).map(drop),
        };
        let issues = result.map_or_else(|invalid| invalid.listed(), |()| json!([]));
        assert_eq!(issues, case["errors"], "{document}");
    }
}

#[test]
fn embedding_routes_remain_available_but_not_in_the_agent_picker() {
    let copy = copied();
    generate(copy.path(), false).unwrap();
    let picker = "clients/cli/src/commands/currentProdModels.ts";
    let picker = fs::read_to_string(copy.path().join(picker)).unwrap();
    let routes = routes(copy.path());
    assert!(picker.contains("openai/gpt-6.1-sol"));
    for identity in [
        "openai/text-embedding-3-small",
        "gemini/gemini-embedding-001",
        "voyage/voyage-3",
    ] {
        assert!(!picker.contains(identity), "{identity}");
        assert!(names(&routes).contains(&identity), "{identity}");
    }
}

#[test]
fn a_new_model_reaches_only_admitted_providers() {
    let copy = copied();
    let mut catalog = load(copy.path(), "model-catalog/catalog.json");
    let models = catalog["models"].as_array_mut().unwrap();
    let prototype = models
        .iter()
        .find(|model| model["id"] == "openai/gpt-6.1-sol")
        .unwrap()
        .clone();
    for provider in ["openai", "unadmitted"] {
        let mut candidate = prototype.clone();
        let identity = json!(format!("{provider}/catalog-fixture-only"));
        candidate["id"] = identity.clone();
        candidate["params"]["model"] = identity.clone();
        candidate["ui"]["id"] = identity;
        candidate["ui"]["provider"] = json!(provider);
        models.push(candidate);
    }
    store(copy.path(), "catalog.json", &catalog);
    generate(copy.path(), false).unwrap();
    let yaml = fs::read_to_string(copy.path().join("config/litellm.yaml")).unwrap();
    let optional =
        fs::read_to_string(copy.path().join("config/litellm_prod_catalog.json")).unwrap();
    for text in [yaml, optional] {
        assert!(text.contains("openai/catalog-fixture-only"));
        assert!(!text.contains("unadmitted/"));
    }
}

#[test]
fn check_detects_generated_drift() {
    let copy = copied();
    let root = copy.path().to_str().unwrap().to_owned();
    let run = |arg: &str| run(&["--root".into(), root.clone(), arg.into()]);
    assert_eq!(run("--no-check").code, 0);
    let clean = run("--check");
    assert_eq!((clean.code, clean.stderr.as_str()), (0, ""));
    let output = copy.path().join("config/litellm.yaml");
    let text = fs::read_to_string(&output).unwrap();
    fs::write(&output, text.replace('\n', "\r\n")).unwrap();
    assert_eq!(run("--check").code, 0, "line endings are not drift");
    fs::write(&output, text.clone() + "\n# drift\n").unwrap();
    let drift = run("--check");
    let message = "CatalogError: Generated drift: config/litellm.yaml\n";
    assert_eq!((drift.code, drift.stderr.as_str()), (1, message));
    assert_eq!(fs::read_to_string(&output).unwrap(), text + "\n# drift\n");
    fs::remove_file(&output).unwrap();
    assert_eq!(run("--check").code, 1);
    assert!(!output.exists());
}

#[test]
fn a_tampered_pinned_snapshot_fails_before_generation() {
    let copy = copied();
    let mut policy = load(copy.path(), "model-catalog/overlay.json");
    policy["product"] = json!("saas");
    store(copy.path(), "overlay.json", &policy);
    store(copy.path(), "upstream.lock.json", &lock_for(copy.path()));
    let catalog = copy.path().join("model-catalog/catalog.json");
    let mut text = fs::read_to_string(&catalog).unwrap();
    text.push('\n');
    fs::write(&catalog, text).unwrap();
    let failure = generate(copy.path(), false).unwrap_err();
    assert_eq!(
        failure.to_string(),
        "CatalogError: Pinned catalog hash mismatch"
    );
    assert!(!copy.path().join("config").exists());
}

#[test]
fn the_command_line_rejects_what_it_does_not_know() {
    let run = |args: &[&str]| run(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
    for (args, message) in [
        (vec!["--bad", "--help"], "No such option '--bad'."),
        (vec!["-xy"], "No such option '-x'."),
        (vec!["--check=1"], "Option '--check' does not take a value."),
        (vec!["x", "y"], "Got unexpected extra argument(s) (x y)"),
        (vec!["--", "-"], "Got unexpected extra argument(s) (-)"),
        (vec!["--root"], "Option '--root' requires an argument."),
    ] {
        let reply = run(&args);
        assert_eq!(reply.code, 2, "{args:?}");
        assert!(
            reply.stderr.ends_with(&format!("Error: {message}\n")),
            "{}",
            reply.stderr
        );
    }
    let help = run(&["--help", "extra"]);
    assert_eq!((help.code, help.stdout.as_str()), (0, HELP));
}

/// The checks that `test_catalog.py` makes on the reviewed data itself.
mod reviewed_data {
    use super::*;

    fn committed(name: &str) -> Value {
        let routes = routes(&repository());
        let found = routes.iter().find(|route| route["model_name"] == name);
        found.unwrap_or_else(|| panic!("no route {name}")).clone()
    }

    fn cost(info: &Value, name: &str) -> f64 {
        info[name].as_f64().unwrap()
    }

    #[test]
    fn terra_is_a_responses_model_with_public_prices_and_reasoning() {
        let catalog = load(&repository(), "model-catalog/catalog.json");
        let models = catalog["models"].as_array().unwrap();
        let terra = models
            .iter()
            .find(|model| model["id"] == "openai/gpt-6.1-terra")
            .unwrap();
        assert_eq!(terra["info"]["mode"], "responses");
        assert_eq!(cost(&terra["info"], "input_cost_per_token"), 0.000001);
        assert_eq!(cost(&terra["info"], "output_cost_per_token"), 0.000005);
        let cached = cost(&terra["info"], "cache_read_input_token_cost");
        assert_eq!(cached, 0.00000005);
        assert_eq!(
            terra["ui"]["reasoningEfforts"],
            json!(["none", "low", "medium", "high", "xhigh", "max"])
        );
        let route = committed("openai/gpt-6.1-terra");
        assert_eq!(route["model_info"]["mode"], "responses");
        let dropped = &route["litellm_params"]["additional_drop_params"];
        assert!(dropped.as_array().unwrap().contains(&json!("temperature")));
    }

    #[test]
    fn minimax_region_is_optional_for_native_routes_only() {
        let routes = routes(&repository());
        let of = |prefix: &str| {
            let routes = routes.iter();
            routes
                .filter(|route| route["model_name"].as_str().unwrap().starts_with(prefix))
                .collect::<Vec<_>>()
        };
        let (native, plans) = (of("minimax/"), of("minimax_plan/"));
        assert_eq!((native.len(), plans.len()), (5, 2));
        for route in native {
            let params = &route["litellm_params"];
            assert_eq!(params["model"], route["model_name"]);
            assert_eq!(params["api_key"], "os.environ/MINIMAX_API_KEY");
            assert!(params.get("api_base").is_none());
        }
        for route in plans {
            let params = &route["litellm_params"];
            assert!(params["model"].as_str().unwrap().starts_with("openai/"));
            assert_eq!(params["api_base"], "https://api.minimax.io/v1");
        }
    }

    #[test]
    fn zai_routes_drop_only_the_unsupported_completion_cap() {
        let catalog = load(&repository(), "config/litellm_prod_catalog.json");
        let routes = catalog["routes"].as_array().unwrap().iter();
        let zai: Vec<_> = routes
            .filter(|route| route["model_name"].as_str().unwrap().starts_with("zai/"))
            .collect();
        assert_eq!(zai.len(), 6);
        for route in zai {
            let dropped = &route["litellm_params"]["additional_drop_params"];
            assert_eq!(*dropped, json!(["max_completion_tokens"]));
        }
    }

    #[test]
    fn opencode_go_budget_prices_cover_published_conditional_rates() {
        let catalog = load(&repository(), "model-catalog/catalog.json");
        for (identity, rates) in [
            ("opencode_go/deepseek-v4.1-flash", [0.30, 1.20, 0.006]),
            ("opencode_go/minimax-m3", [0.60, 2.40, 0.12]),
        ] {
            let mut models = catalog["models"].as_array().unwrap().iter();
            let model = models.find(|model| model["id"] == identity).unwrap();
            let route = committed(identity);
            let fields = [
                "input_cost_per_token",
                "output_cost_per_token",
                "cache_read_input_token_cost",
            ];
            for (field, rate) in fields.into_iter().zip(rates) {
                let expected = rate / 1_000_000.0;
                for info in [&model["info"], &route["model_info"]] {
                    let difference = (cost(info, field) - expected).abs();
                    assert!(difference <= expected * 1e-6, "{identity} {field}");
                }
            }
        }
    }

    #[test]
    fn mimo_routes_use_the_inference_host_and_preserve_model_ids() {
        for slug in ["mimo-vl", "mimo-rl", "mimo-7b"] {
            let params = committed(&format!("openai/{slug}"))["litellm_params"].clone();
            assert_eq!(params["api_base"], "https://api.xiaomimimo.com/v1");
            assert_eq!(params["model"], format!("openai/{slug}"));
            assert_eq!(params["api_key"], "os.environ/XIAOMI_MIMO_API_KEY");
        }
    }

    #[test]
    fn private_and_duplicate_identities_are_rejected() {
        let mut data = load(&repository(), "model-catalog/catalog.json");
        for identity in ["auth/private", "subscription/private", "runyour/private"] {
            let mut private = data.clone();
            private["models"][0]["id"] = json!(identity);
            let error = Catalog::new(&private).map(drop).unwrap_err().to_string();
            assert!(error.contains("Private route"), "{error}");
        }
        let first = data["models"][0].clone();
        data["models"].as_array_mut().unwrap().push(first);
        let error = Catalog::new(&data).map(drop).unwrap_err().to_string();
        assert!(error.contains("Duplicate model"), "{error}");
    }
}
