# Yet Another Bench Script

`assets/yabs.b64` contains the vendored YABS script. Run `scripts/update-yabs.sh`
to refresh it and update the version, commit and SHA-256 constants in
`sbm_parser::bench`. The digest covers the decoded script. The benchmark
integration suite checks the launcher and output parser on Linux.

The command generator starts a detached run with `setsid`. Its state and
output live in the run directory, so callers can poll or cancel independently
of the connection that started it. `owner` and Linux process-start ticks
identify the run before cleanup or cancellation.
