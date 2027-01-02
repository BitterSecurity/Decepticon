# Saved conversation checkpoints

Use [checkpoints.json](checkpoints.json) to check a reader against synthetic
responses. For each case read the state of thread `saved`. Combine the
top-level properties in `fields` with a valid `values` object containing
a message. A case marked `valid` passes this identity check. On failure
return an error without exposing the message.

Current and parent checkpoints are independent. A non-null reference must
name the requested thread. Either the top-level or nested revision ID may
be absent or null for older responses. A supplied ID must be a string with
at least one character outside Unicode White_Space and U+FEFF. When both
IDs are present compare them exactly, including surrounding whitespace.

This fixture covers revision identity only. Clients still need to check
permissions and the conversation scope before displaying any data.

## Saved conversation pages

[pages.json](pages.json) describes synthetic results in descending update order.
Number the rows from zero. Only the last conversation has the requested name.
Use 100 rows per page. Legacy responses omit pagination headers. Otherwise,
return the exclusive end offset as X-Pagination-Next when more rows exist
and report X-Pagination-Total as the smaller of the row count and end plus one.

- `lookup` describes the launcher's name lookup. It searches only the first
  page. A match there is usable even if the list may continue. A missing
  match on an incomplete page must not be reported as an absent conversation.
- `offsets` describes the TUI's full list traversal. Each additional request
  repeats the last row for consistency and the result contains each ID once.
  A full page without headers requires a follow-up request.
