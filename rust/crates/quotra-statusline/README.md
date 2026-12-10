# quotra-statusline

Standalone, explicitly opt-in storage adapter for `quotra-claude::statusline`.
There is no automatic home discovery, executable launch, integration, credential
write, network request, or user-settings change on crate load. Callers must
supply an absolute, trusted Claude home and the exact managed command to
`Bridge::new`; then explicitly call `install`, `remove`, `collect`, or `read`.
`display_line` is independent of collection, so collection failures need not
suppress the user's status line. Callers should not log inputs or credentials.

* Install refuses an unrelated non-null statusLine; remove only removes the
  exact managed command. Duplicate-key or malformed settings are rejected.
  Unrelated JSON values retain their original bytes; top-level formatting/order
  can change. A missing settings file is created without overwriting a new one.
* Settings and credentials are read in bounded chunks and checked twice for
  content and file identity. Existing Windows settings use an ACL-protected
  temporary file and `ReplaceFileW` without ignoring ACL merge errors. On
  non-Windows systems changing an existing settings file returns `Unsupported`
  rather than losing ownership or ACLs. A missing settings file can be created.
* Quota samples contain only the two quota windows, timestamp, and fingerprint;
  sessions bind once to a credential fingerprint. Samples and binding reads are
  bounded. Credentials are rechecked before publishing and after reading;
  malformed, expired, future, mismatched, or oversized samples are not used.
* Existing links/reparse points, nonregular files and untrusted path forms are
  rejected. The home and its ancestors **must not be writable by an adversary**:
  path checks are not descriptor-relative and cannot stop hostile directory
  swaps. Locks serialize only cooperating bridge writers. There is no filesystem
  compare-and-swap: an external writer can race the final comparison and rename,
  and a login can change just after its final check. Do not use this adapter where
  those residual races are unacceptable. ACL-only changes are not compared.
* An inert `.quotra-statusline.lock` is retained in the home and sample directory
  for cooperative locking. Failed operations may also leave a session binding,
  which deliberately prevents that session from rebinding after a login change.

Run `cargo test --offline`. Set `QUOTRA_TEST_SCRATCH_ROOT` to use a specific
absolute scratch directory; otherwise tests use this crate's `target/test-scratch`.
Tests create unique synthetic homes and credentials only; none discovers a real login.
