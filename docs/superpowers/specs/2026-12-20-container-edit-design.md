# Editing standalone containers

From Services or the Inspector, open Edit container… for a standalone Docker container. Load its current name, restart policy, published ports, environment, bind and volume mappings and command into a form. Keep the image fixed. Stack members continue to use Compose. Show the host and original name before applying, including a typed name for destructive changes in Production. Recheck the target at submission and on the engine.

## Approaches

In-place editing alone avoids downtime but leaves most run settings fixed. The selected design uses Docker rename and update for name and restart policy, with explicit confirmation of recreation for changes to run settings. Warn about loss of the original writable layer and downtime. Preserve mounted data, keep stopped containers stopped, and attempt recovery if the replacement fails. Reject configurations that cannot be replayed safely.

Show runtime, network addresses, mounts, exit and health details when available on all containers. Keep environment values and command arguments out of snapshots, diagnostics and logs. Support offline simulation and respect read-only connections.
