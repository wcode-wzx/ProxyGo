# Called via sh -s with numeric arguments only. No listeners or files are left behind.
set -eu
if command -v python3 >/dev/null 2>&1; then
  exec python3 - "$@" <<'PY'
import errno, socket, sys

port = int(sys.argv[1])
reserved = set(map(int, sys.argv[2:]))

def try_bind(number):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        try:
            sock.bind(('127.0.0.1', number))
        except OSError as exc:
            if exc.errno == errno.EADDRINUSE:
                return 'busy', 0
            if exc.errno == errno.EACCES:
                return 'denied', 0
            raise
        return 'available', sock.getsockname()[1]

reason, _ = try_bind(port)
if reason == 'available' and port in reserved:
    reason = 'reserved'
suggested = 0
if reason != 'available':
    # Prefer a nearby unprivileged port, then let the kernel pick one.
    first = max(1024, port + 1)
    for candidate in list(range(first, min(first + 16, 65536))) + [0] * 4:
        if candidate in reserved:
            continue
        _, actual = try_bind(candidate)
        if actual and actual != port and actual not in reserved:
            suggested = actual
            break
print('proxygo-port|{}|{}|bind'.format(reason, suggested))
PY
fi
# Minimal Linux machines may have iproute2 but no Python interpreter.
if command -v ss >/dev/null 2>&1; then
  sockets=$(ss -H -ltn4)
  printf '%s\n' "$sockets" | awk -v args="$*" '
    BEGIN {
      n = split(args, ports, " ")
      port = ports[1]
      for (i = 2; i <= n; i++) reserved[ports[i]] = 1
    }
    { split($4, localaddr, ":"); used[localaddr[2]] = 1 }
    END {
      reason = used[port] ? "busy" : (reserved[port] ? "reserved" : "available")
      suggestion = 0
      if (reason != "available") {
        first = (port < 1024 || port == 65535) ? 18080 : port + 1
        for (i = first; i < first + 16 && i <= 65535; i++) {
          if (!used[i] && !reserved[i] && i != port) { suggestion = i; break }
        }
      }
      print "proxygo-port|" reason "|" suggestion "|ss"
    }
  '
else
  echo '远程系统缺少 python3 和 ss，无法检测端口。' >&2
  exit 1
fi
