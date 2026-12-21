# quotra-linux-statusline

A separate Linux-only, explicitly invoked CLI. It never launches Claude or
initiates network requests.

## Collection and installation temporarily unavailable

**Do not install this collector.** The producer payload has no trustworthy
account identity. A payload from account A may arrive after local credentials
have switched to B; reading or fingerprinting B cannot establish which account
produced it. Session bindings and before/after checks do not solve this problem.
Previous collection could also overwrite a foreign
`quotra/statusline-usage.json`. Until producer provenance and safe destination
ownership can be established, this standalone adapter fails closed:

- `collect --home DIR` displays valid input, warns on stderr, and **never
  publishes a sample, accesses credentials, creates directories, or writes
  files**. The home argument is accepted for compatibility but is not resolved
  or accessed. Existing samples are not removed or refreshed and may be stale.
- `install --home DIR` and `prepare-install --home DIR` always refuse with exit
  4 and a generic warning, without accessing settings or creating directories.
  No installation proposal is produced. Do not manually install `collect` as
  a workaround; it is intentionally nonfunctional as a collector.
- `display` only renders stdin and does not access a home, settings or
  credentials. Both display paths sanitize terminal control/bidirectional
  characters and bound display text to 512 UTF-8 bytes, plus a trailing newline.

These guarantees concern this CLI, not other Quotra crates or older installed
binaries. Replace or disable any old executable independently; this version
does not modify an existing installation automatically. Fingerprints and session
markers are not authenticated producer identities. No strict account
authentication is claimed, and no real Claude integration was tested.

## Usage and removal preview

From this directory on Linux, with dependencies already cached:

```sh
cargo build --offline --locked
/path/to/quotra-linux-statusline display < synthetic-input.json
```

For an existing entry created by a previous version, `uninstall --home DIR`
is a no-op when no statusline exists and refuses to modify a file containing
any statusline, including its own. `prepare-uninstall --home DIR` can print a
proposed full JSON document removing the exact managed entry from the same
executable location and home; it does not write settings. It refuses foreign or
managed-looking objects with extra fields, duplicate keys, malformed/oversized
JSON, and unsafe files. Unrelated values retain their original JSON byte
representations; top-level order, key escaping and whitespace may change.

Preview output can contain private settings; do not send it to logs or an
untrusted destination. A preview is not a transaction. If manually removing an
existing entry, first stop all settings writers and independently verify the
original file has not changed. Do not redirect the preview directly to
`settings.json`: the shell would truncate it before the program reads it.
Automatic rollback and file metadata preservation are not promised for manual
edits. Linux has no ordinary operation to replace/remove a file only when both
its inode and contents remain unchanged; check-then-rename is not safe against
uncooperative writers.

For removal/preview, the chosen absolute home must exist, be owned by the
effective UID and have no group/other access; its ancestors must be root- or
UID-owned, not group/other writable, and not symlinks. The executable and its
ancestors must be trusted; the executable must be a singly linked regular file,
not group/other writable, and executable. Existing settings must be a singly
linked, UID-owned private regular file. Paths must be UTF-8 without shell-control
characters. These path-based checks assume trustworthy filesystem semantics and
no malicious same-UID process or privileged actor; they do not prevent directory
swaps and may reject legitimate shared or WSL DrvFS configurations.

Invalid command syntax exits 2, invalid input 3, refused settings operations 4,
failed stdout 5 and caught panics 70. Input is bounded to 1 MiB. A producer that
never sends EOF can block indefinitely. Warning and error messages do not include
input, paths, settings or credentials.

## Synthetic tests

`cargo test --offline --locked` runs parsing, quoting and protocol tests using
synthetic values; the protocol tests do not establish producer identity.
`tests/chroot_smoke.py` exercises the actual binary with synthetic input,
settings and credentials in a tmpfs chroot with an isolated HOME. Inotify
watches test that collection and refused installation do not open or modify
synthetic home contents, including credentials, or create transient files.
The tests also cover a foreign existing sample, a missing destination, refusal
with existing and missing settings, legacy uninstall preview, terminal bidi
filtering and malformed/unsafe settings. They do not invoke Claude.

Run in disposable mount, PID **and network** namespaces as Linux root, with two
absolute paths and a pre-cached toolchain:

```sh
cargo test --offline --locked
cargo build --offline --locked
QUOTRA_TEST_SCRATCH_ROOT=/absolute/scratch \
QUOTRA_TEST_BINARY="$PWD/target/debug/quotra-linux-statusline" \
  unshare --mount --pid --net --fork python3 tests/chroot_smoke.py
```

The smoke test mounts tmpfs and proc inside the scratch root and unmounts them
afterward. It does not establish real desktop behavior, crash recovery,
adversarial races, ACL portability, or compatibility with a real Claude
process.
