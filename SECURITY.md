# Security Policy

## Supported Versions

| Version | Supported |
| :--- | :--- |
| `0.1.x` | :white_check_mark: |

## Security Architecture
- **Loopback-Only Server:** `snaprecall serve` binds strictly to `127.0.0.1` (localhost).
- **Path Allowlisting:** `/api/image` and `/api/open` validate every requested file path against the SQLite `images` table before reading or opening it, preventing arbitrary filesystem reads.
- **Offline Execution:** Zero external CDN scripts or remote API calls in the Web UI.

## Reporting a Vulnerability
If you discover a security vulnerability, please **do not** open a public issue. Report it privately to:
- **Email:** `jojinn1709@gmail.com`

Please include steps to reproduce and the affected version. You will receive a response as soon as possible.
