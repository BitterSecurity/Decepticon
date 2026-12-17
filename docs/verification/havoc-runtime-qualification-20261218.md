# Havoc optional runtime qualification

The pinned Havoc image previously copied the binary into a root-owned
`/opt/havoc` and ran as `havoc`. Its entrypoint then tried to create a profile
under that directory. The fixed profile also held an operator password.
Upstream `FindSystemPackages()` checks both MinGW compilers and NASM before the
teamserver listens, but the old runtime image contained none of them.

The image now owns only `data` and `profiles` as the non-root `havoc` user.
First start requires a readable password file at
`/run/secrets/havoc_operator_password`, or an explicit
`HAVOC_OPERATOR_PASSWORD_FILE`. The generated profile is written through a
private temporary file before it becomes authoritative. It has mode `0600` and
contains one `decepticon` operator. Passwords must be 20–128 characters from
`A–Z`, `a–z`, `0–9`, `.`, `_`, `@`, `#`, `%`, `+`, or `=`. The entrypoint does not
print the password. An existing private profile can restart without the file.
The minimal `Demon` defaults follow the pinned upstream sample. Havoc's
`SendProfile` dereferences that block during teamserver startup, even when no
agent listener is configured. The first hosted runtime attempt exposed this
requirement: it created the private profile and then panicked at
`teamserver/pkg/events/events.go:96` because `Demon` was absent. The profile
now includes the required block. The exact-head hosted rerun (`f9adc4da`,
job `154551730919`) built the image and passed private teamserver startup
and TLS readiness checks.
The runtime stage includes the compilers and NASM checked at startup. No
listener is preconfigured; the teamserver port remains internal to its Docker
network namespace.

`docker-compose.havoc.yml` remains an opt-in profile. The password-file bind
uses `/dev/null` when no operator file is supplied, so an unconfigured first
start refuses rather than using a shared credential. To start it, set
`HAVOC_OPERATOR_PASSWORD_FILE` to an absolute path to a random password file
readable by UID `havoc` in the container. Keep the profile volume private.
The Compose override does not publish host ports.

The hosted smoke builds the exact image, rejects missing credentials, and
starts one container with `--network none` and no published ports. It checks
the internal teamserver endpoint, profile mode, non-root UID, and absence of
the password in logs. This branch does not enable the workload through
opscontrol. A listener, operator client session, and OpenShell admission need
their own authorization and verification before that step.

`bash -n containers/c2-havoc-entrypoint.sh`, `git diff --check`, and Compose
configuration with an empty temporary `.env` passed locally. ShellCheck was
not installed. The local full Docker build was requested through the shared
build slot and exited 75 before Docker ran: C: had 1.5 GiB free against the
5 GiB floor, while WSL had 758.6 GiB free. The hosted runtime smoke on
`f9adc4da` passed: first start without a password was refused; a container
with `--network none` and no published ports started, served its internal
TLS endpoint, ran as non-root, and held a `0600` profile with a `Demon`
block. Its random operator password did not appear in logs. The smoke does
not exercise a client login, listener, or OpenShell admission.
