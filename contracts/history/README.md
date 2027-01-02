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
