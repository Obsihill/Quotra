# quotra-statusline-cli

CLI adapter for the `quotra-statusline` bridge. The Windows Quotra installer
includes this helper and `claude-statusline.ps1`. The widget registers them
for signed-in profiles with no status line. The collector reads `.credentials.json`
to bind observations and writes quota data and session bindings. Tests use
disposable local Claude homes and simulated input.

The helper accepts one JSON document on stdin, up to 1 MiB of UTF-8, and
prints a sanitized display line of up to 512 bytes. Only quota fields, capture
time and local fingerprints enter the sample. Collection failures leave the
display line available and produce a generic warning on stderr.

## Explicit interface

* `quotra-statusline-cli remove-auto` — on Windows, clean up the matching
  auto-registered command when uninstalling Quotra.

* `quotra-statusline-cli display` — read one JSON document from stdin, print the
  model and optional percentage fields; no filesystem access.
* `quotra-statusline-cli collect --home ABSOLUTE_TRUSTED_HOME` — same output;
  explicitly allow the bridge to read that home's `.credentials.json` and create
  or update session bindings and quota sample there. Does not alter settings.
* `quotra-statusline-cli collect-default` — use the current Claude Code home,
  honoring `CLAUDE_CONFIG_DIR` or the standard profile. The packaged PowerShell
  script uses this command unless an explicit `-ClaudeHome` is provided.
* `quotra-statusline-cli install --home ABSOLUTE_TRUSTED_HOME --command EXACT_COMMAND`
  and `quotra-statusline-cli remove --home ABSOLUTE_TRUSTED_HOME --command EXACT_COMMAND`
  — explicitly change that home's `settings.json`. `EXACT_COMMAND` is stored as
  supplied, not constructed, escaped, validated as a safe shell command, or
  executed here. It must be the identical string for removal. A caller who elects
  to use this in Claude must independently construct and validate shell-specific
  quoting for an absolute executable and explicit `collect --home` arguments.
  Never put credentials or other secrets in command arguments; they can be visible
  in process listings and, for install, settings.

Argument order is exact. `install` refuses an
unrelated non-null statusline; `remove` leaves an unrelated command untouched.
Bridge restrictions and residual races apply; see `../quotra-statusline/README.md`.
For example, a home and every ancestor must be trusted against adversarial writes:
link/reparse checks are not descriptor-relative. Cooperating locks do **not**
exclude other writers; the final settings comparison and replace are not a CAS,
credential changes can race the final check, and ACL-only changes are not
compared. Existing settings replacement is unsupported on non-Windows platforms.
No cleanup or atomic rollback is guaranteed on a crash: retained lock files,
incomplete or permanent session bindings, and temporary files may remain.
In particular, a new binding is created before sample publication, and may prevent
a session from rebinding following an incomplete run. A killed subprocess test
only covers termination before stdin EOF, not during a filesystem operation.

## Privacy and errors

The bridge stores no prompt, token or raw credential in the quota sample, but
stores a credential fingerprint and the validated session ID **in a filename**;
these are sensitive, linkable metadata. Input can place arbitrary alphanumeric
text in that ID. On Windows new sample/binding files inherit directory ACLs;
the caller must restrict the selected directory's access. Neither inputs nor
credentials are logged by this program, but the model display name comes from
stdin and is printed without secret redaction: do not put secrets in that field.
This is not an anonymity or memory-zeroization guarantee. Crash dumps or external
process monitoring can capture private data.

Read to EOF is bounded to 1 MiB plus one byte, but has no time limit: a producer
that neither reaches EOF nor exceeds the limit can block indefinitely. Collection
is attempted before stdout, so a broken output pipe can still follow a completed
collection. A valid display exits 0 even if collection fails, with the generic
`collection unavailable` warning on stderr. Invalid arguments exit 2, invalid or
oversized stdin exits 3, settings failure exits 4, stdout failure exits 5, and a
caught unwinding panic exits 70. Panics use a suppressed hook; abnormal process
termination or abort is outside this guarantee. Error text never includes input,
settings, paths, command or underlying errors.

## Tests

Set `QUOTRA_TEST_SCRATCH_ROOT` to a caller-chosen absolute scratch directory and
run `cargo test --offline --locked`. Tests use only unique disposable synthetic
homes, synthetic credentials and process stdio. On Windows they cover settings
replacement and unrelated raw JSON preservation; they do not execute the installed
command through Claude or a shell. Test builds may use networking dependencies,
but the CLI code does not initiate requests.
