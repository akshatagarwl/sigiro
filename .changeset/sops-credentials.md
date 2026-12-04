---
"sigiro": minor
---

The CLI now keeps its hosted login in a sops file encrypted to your age key (`credentials.sops.json` under the config directory), not the operating-system keychain. Reading the macOS keychain stalled every client command (`status`, `mcp`) by 1.5 to 15 seconds, even against a local server; with no login there is now no delay, and a stored login decrypts in about 20 ms. Logins kept in the keychain are not read any more: install `sops` and an age key, run `sigiro auth login` again, and remove the old entry with `security delete-generic-password -s sigiro -a hosted-oauth` on macOS.
