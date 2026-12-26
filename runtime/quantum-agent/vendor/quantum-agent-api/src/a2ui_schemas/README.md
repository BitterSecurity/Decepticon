These A2UI v0.9 schemas come from
[`a2ui-project/a2ui`](https://github.com/a2ui-project/a2ui) commit
`19919ef4c8ad3185867f70386fa4669284d7714c`. The upstream files use the
Apache License 2.0, copied in [LICENSE-APACHE-2.0](../../LICENSE-APACHE-2.0).

The local files add a top-level `$comment` recording their source and remove
documentation annotations. Their validation rules,
references, definitions, properties, and required fields match that upstream
commit.

| File | Local change |
| --- | --- |
| `client_capabilities.json` | Removed 14 `description` fields and one `title` field. |
| `client_data_model.json` | Removed three `description` fields. |
| `client_to_server.json` | Removed 12 `description` fields and two `title` fields. |
| `server_to_client.json` | Removed 15 `description` fields. |

At runtime, `a2ui.rs` relaxes catalog references so a custom catalog component
body remains opaque. This runtime change does not alter the JSON files.
