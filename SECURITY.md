# Security Policy

## Supported versions

Fixes target the current Rust Android and Linux Monitor sources. Include the affected commit or release. [Releases](https://github.com/Clementine-Miles/RUSerBox/releases)

## Reporting a vulnerability

Report vulnerabilities privately through the repository's Security tab. [Report a vulnerability](https://github.com/Clementine-Miles/RUSerBox/security/advisories/new)

Include these details in your report.

- The affected Android, Monitor or shared Rust component
- The version and affected transport, such as SSH or Monitor HTTPS
- Reproduction steps and the impact
- A proof of concept if available

The report stays private until a fix is released. Credit is given in the advisory unless you ask otherwise.

## Scope

This policy covers the repository's Android app, Linux Monitor service and shared Rust crates.

Out of scope:

- vulnerabilities in the servers you manage, or in third-party software the app talks to (OpenSSH, Docker, libvirt, Proxmox VE, a BMC);
- dependencies with a published advisory that do not affect RUSerBox. Report those upstream; Dependabot tracks them here;
- attacks that need an already unlocked device or an already compromised server account.
