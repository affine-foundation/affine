# Security policy

Report suspected vulnerabilities privately. This includes failures of kernel
isolation, capability checks, image authentication, or device and DMA confinement, ...

Use [GitHub private vulnerability reporting](https://github.com/affine-foundation/affine/security/advisories/new)
if the repository offers **Report a vulnerability**. If that option is
unavailable, email the maintainer at <diaviekone13@gmail.com> with the subject
`[Affine security]`. Use [GitHub Issues](https://github.com/affine-foundation/affine/issues)
for ordinary bugs.

Include the affected commit or release, the platform and configuration
(including the emulator version if applicable), and the observed behavior and
impact. Share any relevant logs privately and remove credentials and unrelated
personal data. Coordinate public disclosure with the maintainer.

Fixes target the default branch (`master`). Older revisions receive backports
only when maintainers announce them.

## Supported Versions

| Version | Supported          |
| ------- | ------------------ |
| 0.1.x   | :white_check_mark: |
