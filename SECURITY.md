# Security

## Supported versions

Only the latest release gets security fixes. Update from **Settings → Update** or with `sudo systemctl start browser-t-update`.

## Reporting a vulnerability

Please don't open a public issue. Report it privately through [GitHub security advisories](https://github.com/toscani-tenekeu/browser-t/security/advisories/new).

Include the version, the steps to reproduce and the impact. You'll get an answer within a few days, and credit in the release notes if you want it.

## Design notes

- One password, hashed with argon2. Sign-in is rate-limited, and cookies are HttpOnly, Secure and SameSite=Strict.
- The browser and the downloaders run as a dedicated `browser-t` user. A firewall chain blocks that user from private networks and from the server's own addresses.
- The app listens on `127.0.0.1` only and is meant to sit behind HTTPS.
