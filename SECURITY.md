# Security

SŌT processes voice locally. Audio never leaves the local network, is
never written to disk, and is never logged.

## Reporting

Report vulnerabilities privately to the repository owner through GitHub
before public disclosure. Include reproduction steps and affected version.

## Design rules

- Pairing uses a documented, reviewed protocol. No hand-rolled crypto.
- Secrets live in Windows DPAPI and Android Keystore, never in JSON,
  logs, or mDNS records.
- No runtime internet access, telemetry, or analytics.
- No keyboard logging and no reading the focused field's content.
- Models ship inside the installer with pinned SHA-256 hashes. Nothing
  executable is downloaded after install.
