# Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

Orbit has applied to the SignPath Foundation open source program. Once approved, the Windows release files (`Orbit.exe` and the installer) are signed with a certificate issued to SignPath Foundation. Until then, releases are unsigned.

## What gets signed

Only files built by the [Release workflow](.github/workflows/release.yml) on GitHub Actions from a version tag of this public repository, as described in [How the installer is made](README.md#how-the-installer-is-made). Nothing built on a personal computer is ever signed. The Visual C++ runtime DLLs shipped next to `Orbit.exe` are Microsoft's own files and keep Microsoft's signature.

## Team roles

| Role | Members |
|---|---|
| Committers and reviewers | [Cameloot](https://github.com/Cameloot) |
| Approvers | [Cameloot](https://github.com/Cameloot) |

Changes from anyone else come in through pull requests and are reviewed by a reviewer before merging (branch protection with code owners on `main`). Every signing request is approved by hand by an approver, release by release. Multi-factor authentication is required on GitHub and SignPath for every member.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. See [PRIVACY.md](PRIVACY.md) for the connections Orbit makes and why.
