# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `1.0.x` | Yes |
| `< 1.0.0` | No |

## Security Architecture (6 Core Invariants)

Naru Browser is built around strict boundary invariants enforced in the Rust host (`cef-host`, `naru-browser`, `naru-server`):

1. **D-1 Zero-TCP Bridge & Least Privilege**: Extension-to-host communication runs over the pinned `https://naru-api.localhost/` scheme with origin/initiator verification and strict top-level / non-OTR checks on sensitive routes.
2. **D-2 Mandatory Chromium Native Sandbox**: `no_sandbox: 0` is enforced and sandbox-disabling / remote-debugging flags are stripped in release builds.
3. **D-3 Isolated JS REPL**: In-memory request context, fail-closed dead proxy settings, blocked network requests, and strict CSP (`default-src 'none'`).
4. **D-4 Job Object Child Process Isolation**: Helper and tool subprocesses (`naru-browser-mcp`, `naru-pdf-text`, MCP servers) are assigned to Windows Job Objects (`KILL_ON_JOB_CLOSE`) with allowlisted environment variables.
5. **D-5 Defensive Read-Only External DB Access**: Imported browser profiles are read strictly with `SQLITE_OPEN_READONLY`, `TRUSTED_SCHEMA = 0`, and column allowlists.
6. **D-6 Memory, DOM, Server & NTFS Hygiene**: Plaintext secrets are zeroized, extension DOM sinks are statically verified (`Verify-ExtensionTypes.cjs`), and private directories/files enforce NTFS `SE_DACL_PROTECTED` ACLs.

## Reporting a Vulnerability

- **Do NOT disclose security vulnerabilities in public GitHub issues.**
- Please report security vulnerabilities privately via **GitHub Private Vulnerability Reporting**:
  <https://github.com/donggen122-create/NaruBrowser/security/advisories/new>
- Include only:
  - Naru Browser version (`1.0.0`) and Windows OS version
  - Clear reproduction steps or proof of concept
  - **Never include personal profiles, `vault` files, cookies, tokens, or raw host logs.**
