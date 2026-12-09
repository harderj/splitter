# Splitter

Simple WebApp for splitting bills among friends for trips, etc.

Written in Rust.

## Accounts and sharing

People sign in with their jachar.dk account (Google, GitHub if configured, or email and password): the accounts service lives in the
[homepage repo](https://github.com/harderj/homepage) and runs on 127.0.0.1:8750 on the same server. Everyone sees
only the splitters they're a member of. The one who creates a splitter is its owner; **Share** gives an invite link
(whoever opens it and signs in becomes a member) and adds people by email address (they get access the next time
they sign in with it). Members can see and change everything, add others and leave; only the owner can remove
people, make a new invite link (the old one stops working) and delete the splitter.

**Without an account**, splitters are kept in the browser (localStorage, marked "Saved in this browser only"). Each
change is sent with the whole splitter to `POST /api/local` (`{splitter, method, path, body}`), which loads it into a
throwaway in-memory database, applies the change with the same handlers and answers `{data, state}`; nothing is
stored. Only a splitter's contents can be changed that way (not sharing), within size limits, 300 requests a minute
per client. After signing in, **Move to my account** moves one into the account (`POST /api/splitters/import`).

Several people can work in a splitter at once: pages refresh every 20 seconds (and when you come back to the tab),
and changing a bill someone else changed since you loaded it is refused with a message, rather than overwriting
their change.

Splitters from before accounts get an owner with `splitter adopt EMAIL` (on the server:
`sudo -u splitter SPLITTER_DB=/var/lib/splitter/splitter.db /opt/splitter/splitter adopt you@example.com`).
For local development without the accounts service, `JACHAR_DEV_USER=you@example.com cargo run` treats every request
as signed in as that address. `JACHAR_AUTH_URL`, `JACHAR_LOGIN_URL` and `JACHAR_LOGOUT_URL` point elsewhere than the
defaults (`http://127.0.0.1:8750`, `https://jachar.dk/auth/login`, `https://jachar.dk/auth/logout`).

## Deployment

On a fresh Ubuntu VPS, with the domain's DNS A record pointing to it
and your SSH key in `~/.ssh/authorized_keys`:

```sh
git clone <this repo> ~/repos/splitter && cd ~/repos/splitter
sudo deploy/setup-server.sh splitter.jachar.dk   # hardening, firewall, Caddy (HTTPS), services
deploy/deploy.sh                            # build and (re)start the app
```

To update after pulling new code, just run `deploy/deploy.sh` again.

- The app listens on `127.0.0.1:3000` only; Caddy serves it over HTTPS. Live at https://splitter.jachar.dk.
- Caddy: the site is `/etc/caddy/sites/splitter.caddy`; `/etc/caddy/Caddyfile` just imports `sites/*.caddy`,
  so the same server also hosts jachar.dk and elplan.jachar.dk.
- Database: `/var/lib/splitter/splitter.db`, backed up daily to `/var/lib/splitter/backups/`
  (kept 30 days). Copy them off the server now and then:
  `ssh ubuntu@splitter.jachar.dk 'sudo tar -C /var/lib/splitter -cz backups' > splitter-backups.tgz`
- Logs: `journalctl -u splitter` and `journalctl -u caddy`.
