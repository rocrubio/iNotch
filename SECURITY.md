# Security policy

## Supported versions

Only the latest release gets security fixes.

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's
[private vulnerability reporting](https://github.com/rocrubio/iNotch/security/advisories/new) instead, with steps
to reproduce and the iNotch and Windows versions.

Areas where reports are especially useful: handling of AI API keys (stored in Windows Credential Manager), the
encrypted clipboard history and chat (DPAPI), and parsing of data from the network (Open-Meteo and AI providers).
