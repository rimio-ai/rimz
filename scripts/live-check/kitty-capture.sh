#!/bin/sh
# Record the kitty graphics a held tmux or Zellij room's sidebars send, and tally them.
#
# usage: scripts/live-check/kitty-capture.sh <root> [seconds]
#
# <root> is the room card's "Sandbox root:". Run it from the checkout root. The room's own
# client reports tmux-256color (and answers no kitty queries), so no sidebar sends pixels
# to it. The script detaches that client and attaches a recorded kitty-capable client for
# <seconds> (default 30, which covers the sidebar's 10-second capability refresh): on tmux
# a client reporting xterm-kitty under script(1), and on Zellij a real `zellij attach`
# client in a pty that answers Zellij's startup kitty (i=31/32), pixel-size (CSI 14t/16t),
# synchronized-output (CSI ?2026$p), and Primary DA queries. It leaves the bytes in
# <root>/tmp/kitty.raw and prints two tallies: each distinct graphics command with ids and
# positions masked, then the number of transmits per image id. On Zellij, set
# KITTY_CAPTURE_CTL to a FIFO path to drive the attached client mid-capture (`resize <cols>
# <rows>`, `keys <hex>`, `mark <label>`, `quit`). KITTY_CAPTURE_COLS and KITTY_CAPTURE_ROWS
# size the attached client on both backends (default 200x50, the room client's size). No room
# client is reattached afterwards.
set -eu

[ "$#" -ge 1 ] || { sed -n '3,4p' "$0" >&2; exit 2; }
root=$1 seconds=${2:-30}
cols=${KITTY_CAPTURE_COLS:-200} rows=${KITTY_CAPTURE_ROWS:-50}
xtask=${XTASK:-target/debug/xtask}
mux=$(jq -r .mux "$root/room.json")
session=$(jq -r .session "$root/room.json")
raw="$root/tmp/kitty.raw"

# The machine rarely has xterm-kitty terminfo, so alias it from xterm-256color.
mkdir -p "$root/tmp/terminfo"
infocmp -x xterm-256color | sed '1,/^xterm-256color|/s/^xterm-256color|/xterm-kitty|/' |
    tic -x -o "$root/tmp/terminfo" -

rm -f "$raw"

case "$mux" in
tmux)
    socket="$root/runtime/rimz/tmux/server"
    t() { "$xtask" sandbox in "$root" -- tmux -S "$socket" "$@"; }

    # Control-mode clients (flag 1) are RimZ's own link to the server: leave them attached.
    for client in $(t list-clients -F '#{client_control_mode} #{client_name}' | awk '$1==0{print $2}'); do
        t detach-client -t "$client"
    done

    # xtask sandbox in turns timeout's expected exit 124 into exit 1, so judge the recording by
    # its file instead.
    "$xtask" sandbox in "$root" -- sh -c "TERMINFO='$root/tmp/terminfo' TERM=xterm-kitty \
        timeout $seconds script -qfec \
        'stty cols $cols rows $rows; exec tmux -S $socket attach -t $session' '$raw'" \
        < /dev/null > /dev/null 2>&1 || true
    ;;
zellij)
    # Detach the held room's non-kitty tmux wrapper client if still attached.
    "$xtask" sandbox in "$root" -- tmux kill-session -t room-client > /dev/null 2>&1 || true
    sleep 0.2

    "$xtask" sandbox in "$root" -- env \
        TERMINFO="$root/tmp/terminfo" \
        TERM=xterm-kitty \
        KITTY_CAPTURE_COLS="$cols" \
        KITTY_CAPTURE_ROWS="$rows" \
        KITTY_CAPTURE_CELL_W="${KITTY_CAPTURE_CELL_W:-10}" \
        KITTY_CAPTURE_CELL_H="${KITTY_CAPTURE_CELL_H:-20}" \
        KITTY_CAPTURE_CTL="${KITTY_CAPTURE_CTL:-}" \
        python3 - "$session" "$seconds" "$raw" <<'PY'
import errno, fcntl, os, pty, select, signal, stat, struct, sys, termios, time

session = sys.argv[1]
seconds = float(sys.argv[2])
raw_path = sys.argv[3]
cols = int(os.environ.get("KITTY_CAPTURE_COLS", "200"))
rows = int(os.environ.get("KITTY_CAPTURE_ROWS", "50"))
cell_w = int(os.environ.get("KITTY_CAPTURE_CELL_W", "10"))
cell_h = int(os.environ.get("KITTY_CAPTURE_CELL_H", "20"))
ctl_path = os.environ.get("KITTY_CAPTURE_CTL", "")


def set_winsize(fd, r, c, cw, ch):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", r, c, c * cw, r * ch))


def write_all(fd, data):
    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        view = view[written:]


ctl_fd = None
if ctl_path:
    try:
        ctl_stat = os.lstat(ctl_path)
    except FileNotFoundError:
        pass
    else:
        if not stat.S_ISFIFO(ctl_stat.st_mode):
            print(
                f"KITTY_CAPTURE_CTL exists and is not a FIFO: {ctl_path}",
                file=sys.stderr,
            )
            sys.exit(2)
        os.unlink(ctl_path)
    os.mkfifo(ctl_path)
    ctl_fd = os.open(ctl_path, os.O_RDWR | os.O_NONBLOCK)

master, slave = pty.openpty()
set_winsize(slave, rows, cols, cell_w, cell_h)
pid = os.fork()
if pid == 0:
    os.close(master)
    if ctl_fd is not None:
        os.close(ctl_fd)
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    for fd in (0, 1, 2):
        os.dup2(slave, fd)
    if slave > 2:
        os.close(slave)
    os.execvp("zellij", ["zellij", "attach", session, "options", "--default-mode", "locked"])
os.close(slave)

scan = bytearray()
ctl_buf = bytearray()
written_bytes = 0
deadline = time.monotonic() + seconds
stop_requested = False
eof_early = False
signaled_by_us = False
child_status = None


def respond_queries():
    replies = []
    while scan:
        esc = scan.find(b"\x1b")
        if esc < 0:
            scan.clear()
            break
        if esc > 0:
            del scan[:esc]
        if len(scan) < 2:
            break
        second = scan[1]
        if second == ord("["):
            i = 2
            while i < len(scan) and 0x20 <= scan[i] <= 0x3F:
                i += 1
            if i >= len(scan):
                if len(scan) > 64:
                    del scan[:1]
                    continue
                break
            seq = bytes(scan[: i + 1])
            del scan[: i + 1]
            if seq == b"\x1b[14t":
                replies.append(f"\x1b[4;{rows * cell_h};{cols * cell_w}t".encode())
            elif seq == b"\x1b[16t":
                replies.append(f"\x1b[6;{cell_h};{cell_w}t".encode())
            elif seq == b"\x1b[?2026$p":
                replies.append(b"\x1b[?2026;2$y")
            elif seq == b"\x1b[?996n":
                replies.append(b"\x1b[?997;1n")
            elif seq in (b"\x1b[c", b"\x1b[0c"):
                replies.append(b"\x1b[?62;c")
        elif second == ord("_"):
            if len(scan) < 3:
                break
            if scan[2] != ord("G"):
                del scan[:2]
                continue
            st = scan.find(b"\x1b\\", 3)
            if st < 0:
                if len(scan) > 256:
                    del scan[:3]
                    continue
                break
            payload = bytes(scan[3:st])
            del scan[: st + 2]
            ctrl = payload.split(b";", 1)[0]
            parts = ctrl.split(b",")
            if b"a=q" in parts:
                for p in parts:
                    if p.startswith(b"i=") and p[2:].isdigit():
                        replies.append(b"\x1b_G" + p + b";OK\x1b\\")
                        break
        elif second == 0x1B:
            del scan[:1]
        else:
            del scan[:2]
    for reply in replies:
        write_all(master, reply)


marks_file = open(raw_path + ".marks", "w") if ctl_path else None
with open(raw_path, "wb") as out:
    try:
        while not stop_requested:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            rfds = [master] + ([ctl_fd] if ctl_fd is not None else [])
            ready, _, _ = select.select(rfds, [], [], min(remaining, 0.2))
            if master in ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError as e:
                    if e.errno == errno.EIO:
                        eof_early = True
                        break
                    raise
                if not chunk:
                    eof_early = True
                    break
                out.write(chunk)
                out.flush()
                written_bytes += len(chunk)
                scan.extend(chunk)
                respond_queries()
            if ctl_fd is not None and ctl_fd in ready:
                try:
                    data = os.read(ctl_fd, 4096)
                except BlockingIOError:
                    data = b""
                ctl_buf.extend(data)
                while b"\n" in ctl_buf:
                    line, _, rest = ctl_buf.partition(b"\n")
                    ctl_buf = bytearray(rest)
                    parts = line.decode("utf-8", errors="replace").strip().split()
                    if not parts:
                        continue
                    cmd = parts[0]
                    if cmd == "resize" and len(parts) == 3:
                        cols, rows = int(parts[1]), int(parts[2])
                        set_winsize(master, rows, cols, cell_w, cell_h)
                        os.killpg(pid, signal.SIGWINCH)
                    elif cmd == "keys" and len(parts) == 2:
                        write_all(master, bytes.fromhex(parts[1]))
                    elif cmd == "mark" and len(parts) >= 2 and marks_file is not None:
                        marks_file.write(f"{' '.join(parts[1:])} {written_bytes}\n")
                        marks_file.flush()
                    elif cmd == "quit":
                        stop_requested = True
                        break
    finally:
        exited = False
        reap_until = time.monotonic() + (1.0 if eof_early else 0.0)
        while True:
            try:
                waited, status = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                exited = True
                break
            if waited == pid:
                child_status = status
                exited = True
                break
            if time.monotonic() >= reap_until:
                break
            time.sleep(0.02)

        if not exited:
            signaled_by_us = True
            for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGKILL):
                try:
                    os.kill(pid, sig)
                except ProcessLookupError:
                    break
                wait_until = time.monotonic() + (0.3 if sig == signal.SIGHUP else 0.5)
                while time.monotonic() < wait_until:
                    ready, _, _ = select.select([master], [], [], 0.05)
                    if ready:
                        try:
                            chunk = os.read(master, 65536)
                        except OSError:
                            chunk = b""
                        if chunk:
                            out.write(chunk)
                            written_bytes += len(chunk)
                    try:
                        waited, status = os.waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        exited = True
                        break
                    if waited == pid:
                        child_status = status
                        exited = True
                        break
                if exited:
                    break
        os.close(master)
        if ctl_fd is not None:
            os.close(ctl_fd)
            try:
                os.unlink(ctl_path)
            except OSError:
                pass
        if marks_file is not None:
            marks_file.close()

if child_status is not None and not signaled_by_us:
    if os.WIFEXITED(child_status):
        code = os.WEXITSTATUS(child_status)
        if code != 0:
            print(
                f"zellij attach {session} exited with status {code} (output saved to {raw_path})",
                file=sys.stderr,
            )
            sys.exit(code)
    elif os.WIFSIGNALED(child_status):
        sig_num = os.WTERMSIG(child_status)
        print(
            f"zellij attach {session} terminated by signal {sig_num} (output saved to {raw_path})",
            file=sys.stderr,
        )
        sys.exit(128 + sig_num)
PY
    ;;
*)
    echo "unsupported mux: $mux" >&2
    exit 2
    ;;
esac

[ -s "$raw" ] || { echo "no recording at $raw" >&2; exit 1; }

echo "== graphics commands"
if [ "$mux" = zellij ]; then
    grep -ao "$(printf '\033')_G[^;$(printf '\033')]*" "$raw" |
        sed -E 's/i=[0-9]+/i=N/g; s/p=[0-9]+/p=N/g; s/,[xyXY]=[0-9]+//g' |
        sort | uniq -c | sort -rn
else
    grep -ao "$(printf '\033')_G[^;$(printf '\033')]*" "$raw" | sed -E 's/i=[0-9]+/i=N/; s/[xy]=[0-9]+//g' |
        sort | uniq -c | sort -rn
fi
echo "== transmits per image id"
grep -ao "$(printf '\033')_Ga=t[^;$(printf '\033')]*" "$raw" | grep -o 'i=[0-9]*' | sort | uniq -c
