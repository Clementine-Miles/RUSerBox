# Native Monitor API

The Linux Monitor exposes HTTP/JSON at `/api/v1`. The current protocol is 3,
defined in `crates/protocol`. `GET /api/v1/health` is public and reports
`protocol` and `min_client_protocol`. Other HTTP requests send
`X-SBM-Protocol: 3`. A missing or older version receives HTTP 426 with
`client_too_old`. A malformed header receives HTTP 400 with `bad_protocol`.
Health, OPTIONS and WebSocket upgrades are exempt. The HTTP request for a
WebSocket ticket requires the version header.

## Access and capabilities

The deployment binds plaintext HTTP to loopback. A non-loopback listener
requires TLS. The one Monitor account receives an owner token at sign-in.
Owner and watch tokens can read status, metrics, velocity, history and
capabilities. An owner token is required for password changes, watch-token
management and terminal tickets. [Deployment](BUILDING.md#independent-linux-monitor)

`GET /api/v1/capabilities` returns `version`, `platform`, `access`, `features`,
`retention_days` and `oldest_sample`. It reports `terminal` in `features` when
the service account's login shell is available. `access.ok` describes whether
this caller may open that terminal over the current transport. For an owner
who is denied, `access.why` is `insecure_transport` or `terminal_unavailable`.
For a watch token, `access.ok` is false. `oldest_sample` is an RFC 3339 timestamp
or null for empty history.

| Endpoint | Body and result |
| --- | --- |
| `POST /api/v1/login` | `password`, optional `device` and `name`. Returns an owner `token` and a new `device` token when the device is unrecognized. |
| `PUT /api/v1/me/password` | `current_password` and `new_password` of at least eight characters. Returns HTTP 204. |
| `POST /api/v1/watch-token` | `client_id`. Issues a watch token and replaces an existing token for that ID. |
| `DELETE /api/v1/watch-token` | `client_id`. Revokes the token for that ID. |

Authenticated HTTP requests send `Authorization: Bearer <token>`. The
service keeps up to 64 device identities for 180 days since last use. Login
limits apply per address and per known device, with a shared limit for
unknown callers. Failed reauthentication has its own shared limit. Delays
increase from 1 second up to 5 minutes. Audit records omit credentials.

Invalid or expired credentials receive HTTP 401 with `unauthorized`.
Failed password confirmation receives HTTP 403 with `reauth`. Rate limiting
receives HTTP 429 with `throttled` and `Retry-After`. Changing the password
clears owner leases, watch tokens and remembered devices. It invalidates
terminal tickets and closes active PTYs.

## Metrics

`GET /api/v1/status` and `GET /api/v1/metrics` serve a current sample. A
missing or stale sample receives HTTP 503 with `metrics_unavailable`.

`GET /api/v1/metrics/history?from=<epoch-seconds>&to=<epoch-seconds>`
returns bucketed retained data for the requested range. With no `from`,
`minutes` sets the window length, from 5 minutes to 7 days, with a default
of 60 minutes. `max_points` ranges from 2 to 300 and defaults to 300.
A window with no retained data returns an empty array. The configured
retention limit is 1 to 90 days, with a default of 30.

The collector separates counter totals from rates and uses monotonic
elapsed time. An unavailable rate is excluded from the aggregate mean.
Aggregate network and disk I/O rates are null when the bucket has no
comparable measurements. A measured idle rate is zero. Device-detail fields are omitted when a bucket has no
detail. Each available mount, interface, GPU or temperature stretch
contributes to every overlapping bucket using duration weighting. Interface
detail is already in bytes per second.

`GET /api/v1/velocity` reports network rates and totals, CPU usage, a
timestamp and `is_ready`. Unavailable live values are null. A measured
idle rate is zero. `GET /api/v1/velocity/history?limit=<n>` returns recent
samples, up to the 1,000 samples kept in memory.

## Terminal

An owner requests a 30-second, single-use ticket with
`POST /api/v1/ws-ticket` and `{"purpose":"terminal"}`, then upgrades
`GET /api/v1/terminal/ws` with
`Sec-WebSocket-Protocol: sbm-ticket.<ticket>`. Terminal access requires TLS
or a loopback peer and a usable service-account shell. Browser origins must
match the request scheme and host. The PTY runs as the Monitor service account.

Send `{"type":"open","auth":{"kind":"local"}}` to start the login shell.
Optional `cols`, `rows` and `term` select the initial size and terminal type.
Binary frames carry terminal bytes. `resize` updates dimensions and `close`
ends the session. Shell startup sends `ready` and completion sends `exit`.
Expired or revoked owner leases close the socket. A password change sends
`{"type":"error","code":"password_changed"}` before closing.
