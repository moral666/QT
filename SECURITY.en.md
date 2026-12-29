# Security policy

[Ler em português →](SECURITY.md)

Thank you for taking security seriously. In a project like this one, it matters more than almost anything else.

## Reporting a vulnerability

**Do not open a public GitHub issue for security vulnerabilities.** That would expose the problem before a fix is
available.

Use GitHub's private reporting instead:

1. Go to this repository's **"Security"** tab → **"Report a vulnerability"** (or straight to
   `https://github.com/moral666/QT/security/advisories/new`). This opens a private conversation, visible only to you
   and the maintainer, with no need to exchange PGP keys.
2. Include a description of the problem, the steps to reproduce it and its potential impact (for example, broken
   forward secrecy or an authentication bypass).
3. You will get a reply within 7 days confirming that the report was received.

*(An email address with a PGP key may come later, if the project grows into a larger team. For now, GitHub's private
reporting is the channel that really works.)*

## Coordinated disclosure

- Target for a fix: 90 days from confirmation, adjusted to severity and complexity.
- Reporters are credited publicly once the fix is available, unless they ask to stay anonymous.
- The problem is only made public (CVE, technical article) after the fix has reached most of the people who use the
  project.

## Where to look first

Areas of most interest to anyone looking for vulnerabilities:

- `core/`: anything that compromises forward secrecy, allows replay or breaks AEAD authentication
- The X3DH/PQXDH implementation: signature verification bypass, algorithm downgrade
- `ffi/`: the API used by the apps (history, attachments, app lock), above all any path that lets a key cross the FFI
- `server/`: the relay (authentication, queues, attachments on disk, recovery backups, reports and operator-only
  requests)
- The recovery key (`core/src/recovery.rs`, `ffi/src/recovery.rs`): any way to open or replace someone else's backup
- Badges (`core/src/badge.rs`): accepting a certificate the issuer did not sign, or showing another identity's badge
- Undocumented metadata leaks. `docs/known-limitations.en.md` and `docs/protocol-spec.md` list the limits already
  known and accepted (no need to report those)

Out of scope: social engineering, attacks that already require privileged physical access to the device, phishing.
