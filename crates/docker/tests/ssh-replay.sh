#!/bin/sh
# Exercise Bollard's SSH transport without a daemon, SSH server or network.
# Run from the workspace root on Unix.
set -eu
dir=$(mktemp -d /tmp/dockyard-ssh.XXXXXXXX)
trap 'rm -rf "$dir"' EXIT
cat > "$dir/ssh" <<'STUB'
#!/bin/sh
case "$*" in
    *" -M "*)
        case "$*" in
            *"StrictHostKeyChecking=yes"*"-p 2222 -l dev fixture") exit 0 ;;
            *) exit 5 ;;
        esac ;;
    *" -O "*) exit 0 ;;
    *"docker system dial-stdio") ;;
    *) exit 6 ;;
esac
read -r method path rest || exit 1
test "$method" = GET || exit 2
while read -r line && test "${#line}" -gt 1; do :; done
case "$path" in
    */version*) body='{"ApiVersion":"1.47","Version":"27.3.1"}' ;;
    */info*|*/volumes*) body='{}' ;;
    */containers/json*) body='[{"Id":"aaa"}]' ;;
    */containers/aaa/json*) body='{"Id":"aaa","Name":"/api","RestartCount":0,"State":{"Running":false,"Status":"exited","ExitCode":0}}' ;;
    */networks*|*/images/json*) body='[]' ;;
    */events*|*/logs*) read -r rest; exit 0 ;;
    *) exit 3 ;;
esac
printf 'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: %s\r\n\r\n%s' "${#body}" "$body"
STUB
chmod 700 "$dir/ssh"
PATH="$dir:$PATH" XDG_STATE_HOME="$dir" DOCKER_HOST=ssh://dev@fixture:2222 \
    cargo test --locked -p dockyard-docker --features integration --test integration
