use serde::Deserialize;

use super::GoUrl;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Row {
    raw: String,
    error: String,
    text: String,
    hostname: String,
    port: String,
    moved: String,
}

/// `url.json` holds what Go makes of each address, and of the address after it
/// got another path and lost its query and fragment.
#[test]
fn addresses_are_read_and_printed_as_in_go() {
    let golden = include_str!("../../../../tests/golden/platform/url.json");
    let rows: Vec<Row> = serde_json::from_str(golden).unwrap();
    for row in rows {
        let mut url = match GoUrl::parse(&row.raw) {
            Ok(url) => url,
            Err(error) => {
                assert_eq!(error, row.error, "{:?}", row.raw);
                continue;
            }
        };
        assert_eq!(row.error, "", "{:?}", row.raw);
        assert_eq!(url.to_string(), row.text, "{:?}", row.raw);
        assert_eq!(url.hostname(), row.hostname, "{:?}", row.raw);
        assert_eq!(url.port(), row.port, "{:?}", row.raw);
        url.path = "/new path/é?;".to_owned().into();
        url.raw_query.clear();
        url.fragment = String::new().into();
        assert_eq!(url.to_string(), row.moved, "{:?}", row.raw);
    }
}
