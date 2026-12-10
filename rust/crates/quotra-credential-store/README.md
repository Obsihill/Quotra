# quotra-credential-store

Explicit Windows generic-credential adapter, **not wired to the widget or usage sources**. Construction is inert. `Store::load`, `Store::save`, and `Store::delete` perform IO only when explicitly called. Windows callers supply `WindowsCredentialStore`; `WindowsRawReader` remains available for reads. No PasswordVault, registry, credential enumeration, migration, original-resource access or plaintext-file fallback is implemented.

## Contract and recovery

`Store::save` validates and encodes a value, then performs **one** CredWriteW call; it never deletes first or rolls back. `Store::delete` performs one CredDeleteW call. On native failure, including delete not-found, the result is **indeterminate**: the change may or may not have happened. Do not claim the old key is preserved, retry automatically, or attempt a compensating write. Prompt the user to inspect and, if appropriate, verify the saved credential, then decide whether to retry. Presence alone cannot tell which key is stored. `InvalidInput` is rejected before the write; read failures and malformed data are errors, not absence. `ERROR_NOT_FOUND` from CredReadW alone maps to absence. An inspect/verify is only a snapshot, not proof of durable state or future authorization.

`RawStore`/`RawReader` allow injection. This is not `AtomicCredentialStore`, does not assert atomic failure/visibility semantics, compare-and-swap, cross-process locking, or crash consistency. Another same-user writer can replace a value after a read, during verification, after a successful write, or before delete. Even a successful delete can remove someone else's replacement. Applications requiring exclusive ownership need an independently enforced coordination mechanism; this crate provides none.

## Names and data

Only `QuotraRust.v1.CommandCode.api-key` and `QuotraRust.v1.OpenCodeGo.api-key`, type `CRED_TYPE_GENERIC`, are addressed; fixed username `api-key`, persistence `CRED_PERSIST_LOCAL_MACHINE`, no caller-selected target. The versioned blob is `QuotraRust\0v1\0` followed by nonempty NUL-free UTF-8; total maximum 2,560 bytes. Unknown versions, oversized, invalid, and whitespace-only blobs are rejected without deletion. These targets are distinct from the original resource strings `Quotra.CommandCode` and `Quotra.OpenCodeGo`; their underlying PasswordVault mapping/collision behavior has not been verified live. No claim of interoperability or migration is made.

The Windows API uses the current token's credential set and ordinary Windows access controls/logon-session availability; the prefix is **not** an ACL, privilege boundary, or protection against code with the same user's access. Services, restricted tokens, unattended sessions, policy settings and other environments may not have access; errors are not treated as absence. Do not elevate merely to work around this. Persistence is subject to Windows profile and policy behavior.

Buffers owned by this crate are zeroized on drop, including a best-effort wipe of a bounded CredReadW blob before CredFree. This cannot erase copies retained by the UI, allocator, operating system, network stack, swap, dumps or caller, nor protect against other authorized code. Never log keys, blobs, returned values, or untrusted transport/store diagnostics. Input is borrowed by `save`, so callers must manage their own copies.

## Tests and status

Run `cargo test --offline --locked` with the lockfile and cache populated. Synthetic tests use injected in-memory data and fake write/delete FFI calls; **no test calls the actual Credential Manager, registry, production network, or original resources**. The Win32 implementation compiles on Windows but has **not been exercised against a live vault**, and live behavior, ACLs, persistence, error timing and integration remain unverified. It must be reviewed and tested only with explicit authorization using dedicated isolated targets; tests here prove no Windows atomicity claims.

Microsoft references: [CredWriteW](https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-credwritew), [CredReadW](https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-credreadw), [CredDeleteW](https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-creddeletew), [CREDENTIALW](https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentialw), [CredFree](https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-credfree).
