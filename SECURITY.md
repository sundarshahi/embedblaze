# Security policy

## Supported versions

Security fixes go into the latest release only. Upgrading within 0.x keeps stored vectors valid as long as the
model key (`embedblaze --version`) stays the same; [CHANGELOG.md](CHANGELOG.md) says when it changes.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub: open the repository's **Security** tab and choose
**Report a vulnerability** ([direct link](https://github.com/sundarshahi/embedblaze/security/advisories/new)).
Don't open a public issue. If that form isn't available, email the address on the maintainer's GitHub profile
([@sundarshahi](https://github.com/sundarshahi)). You'll get a reply within a week, and a fix or a plan within 30
days.

These count most:

- text, vectors or the token appearing in a log line, an error answer or `/metrics`;
- a request without the right token that gets a vector, or spends model time;
- a request that crashes the process, or grows its memory past the documented bounds (see
  [docs/security.md](docs/security.md));
- a model file other than the pinned one being loaded;
- a release image whose signature or provenance doesn't check out as described in docs/security.md.

Known limits, not vulnerabilities: anyone who can reach the port can hold connection slots without the token for
up to about 7 s each, and `/health` and `/metrics` need no token. Both are why the port must stay on a private network.
[docs/security.md](docs/security.md) explains these and the rest of the threat model.

Use made-up text in your report.
