# Security

Orbit connects people's computers directly, so security reports are taken seriously.

## Reporting a problem

Please do not open a public issue. Use [Report a vulnerability](https://github.com/Cameloot/orbit/security/advisories/new) on GitHub instead; only the maintainer sees it. Include what you found, how to reproduce it and which version you tested. You will get an answer as soon as possible, and credit in the release notes if you want it.

Things worth reporting include anything that lets someone join a room without a valid invite, impersonate a host or a participant, read or alter the stream, crash or freeze someone else's Orbit from the network, or capture sound or video the sharer did not choose.

## Supported versions

Only the latest release gets fixes. Everyone in a room needs the same version anyway, so updating is the fix.

## How Orbit is built

The threat model and the protections in place are described in [docs/SECURITY.md](docs/SECURITY.md).
