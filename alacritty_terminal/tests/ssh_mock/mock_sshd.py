#!/usr/bin/env python3
"""Mock SSH server used to test kitty graphics over an SSH session.

This is a real SSH server: it speaks SSH-2 (key exchange, encryption,
channel multiplexing) via paramiko, and the real `ssh` client connects to
it. The only thing mocked is authentication (any key or password is
accepted) and the "remote" machine: the requested command runs in a PTY
on this same host, and the PTY output is relayed over the SSH channel in
small, deliberately irregular slices with tiny delays, so the terminal
side experiences SSH-like packetization and latency.

Usage: mock_sshd.py <host-key-file> <remote-app-script>

Prints `PORT <n>` on stdout once it is listening.
"""

import fcntl
import glob
import os
import pty
import random
import shlex
import socket
import struct
import subprocess
import sys
import termios
import threading
import time

import paramiko

# Fixed seed so the fragmentation pattern is reproducible across runs.
SEED = int(os.environ.get("MOCK_SSH_SEED", "1234"))

# When set, shared-memory objects the remote app creates are swept before
# any terminal query is relayed: on a real SSH session the terminal cannot
# see objects that live on the remote host, and icat's "temp file" probe
# medium is also backed by /dev/shm (kitty creates both the t=t probe file
# and the t=s probe object there). Plain files in the app's directories are
# the app's own business and are not touched.
HIDE_REMOTE_FS = bool(os.environ.get("MOCK_SSH_HIDE_REMOTE_FS"))
HIDE_SHM_PREFIXES = ("kitty-tty-graphics-protocol-", "icat-")


def sweep_hidden():
    """Remove the remote app's shared-memory transfer objects."""
    if not HIDE_REMOTE_FS:
        return
    for prefix in HIDE_SHM_PREFIXES:
        for path in glob.glob(f"/dev/shm/{prefix}*"):
            try:
                os.unlink(path)
            except OSError:
                pass


def relay_with_remote_isolation(rng, data):
    """Relay `data` to the client, sweeping first when it carries a probe.

    The remote app always creates its transfer objects before querying the
    terminal about them, so holding the query until the sweep has run makes
    those objects invisible to the terminal deterministically.
    """
    if HIDE_REMOTE_FS and b"a=q" in data:
        sweep_hidden()
        time.sleep(0.002)
        sweep_hidden()
    i = 0
    while i < len(data):
        n = rng.randint(1, 64)
        channel_slice = data[i : i + n]
        i += n
        yield channel_slice


def run_session(channel, command, winsize):
    """Run `command` through a PTY and relay it over the SSH channel."""
    master, slave = pty.openpty()

    # ssh only requests a PTY of the local size; with pipe stdin that is
    # 0x0, so fall back to the size the test terminal is configured with.
    # A real GUI terminal also reports its pixel size in the winsize ioctl,
    # which graphics clients like `kitten icat` require; the 7x14 cell
    # matches what the terminal side of the test reports for CSI 14/16 t.
    cols, rows, xpixels, ypixels = (winsize or (0, 0, 0, 0))[:4]
    cols, rows = cols or 80, rows or 24
    if not xpixels or not ypixels:
        xpixels, ypixels = cols * 7, rows * 14
    fcntl.ioctl(
        slave,
        termios.TIOCSWINSZ,
        struct.pack("HHHH", rows, cols, xpixels, ypixels),
    )

    # paramiko hands the exec request's command over as raw bytes.
    args = shlex.split(command.decode(errors="replace"))

    # Like a real sshd: the child gets a new session with the PTY slave as
    # its controlling terminal, so /dev/tty resolves for clients that open
    # it (kitten icat does).
    def become_session_leader():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        args,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        close_fds=True,
        preexec_fn=become_session_leader,
    )
    os.close(slave)  # the child owns its copies now

    rng = random.Random(SEED)

    def master_to_channel():
        # PTY -> SSH channel, chopped into irregular slices with delays:
        # what the terminal receives looks like it crossed a real network.
        try:
            while True:
                data = os.read(master, 4096)
                if not data:
                    break
                if os.environ.get("MOCK_SSH_LOG_UPSTREAM"):
                    with open("/tmp/mock_upstream.log", "ab") as log:
                        log.write(data)
                for chunk in relay_with_remote_isolation(rng, data):
                    channel.sendall(chunk)
                    time.sleep(rng.uniform(0.0005, 0.002))
        except (OSError, EOFError, paramiko.SSHException):
            pass
        finally:
            try:
                channel.shutdown_write()
            except (OSError, paramiko.SSHException):
                pass

    def channel_to_master():
        # SSH channel -> PTY: keystrokes and terminal replies to the app.
        try:
            while True:
                data = channel.recv(4096)
                if not data:
                    break
                if os.environ.get("MOCK_SSH_LOG_DOWN"):
                    with open("/tmp/mock_downstream.log", "ab") as log:
                        log.write(data)
                os.write(master, data)
        except (OSError, EOFError, paramiko.SSHException):
            pass

    threading.Thread(target=master_to_channel, daemon=True).start()
    threading.Thread(target=channel_to_master, daemon=True).start()

    code = proc.wait()
    time.sleep(0.05)  # let the relay drain any pending output
    try:
        channel.send_exit_status(code)
    except (OSError, paramiko.SSHException):
        pass
    try:
        channel.close()
    except (OSError, paramiko.SSHException):
        pass


class MockServer(paramiko.ServerInterface):
    """Accepts everything; the auth is what is mocked, not the transport."""

    def __init__(self):
        self.winsize = None

    def get_allowed_auths(self, username):
        return "publickey,password"

    def check_auth_publickey(self, username, key):
        return paramiko.AUTH_SUCCESSFUL

    def check_auth_password(self, username, password):
        return paramiko.AUTH_SUCCESSFUL

    def check_channel_request(self, kind, chan):
        return paramiko.OPEN_SUCCEEDED

    def check_channel_pty_request(self, channel, term, width, height,
                                  pixelwidth, pixelheight, modes):
        self.winsize = (width, height, pixelwidth, pixelheight)
        return True
    def check_channel_exec_request(self, channel, command):
        # Must not block: this callback runs on the transport thread, which
        # also has to keep processing incoming packets (stdin data from the
        # terminal side) while the session runs.
        threading.Thread(
            target=run_session, args=(channel, command, self.winsize), daemon=True
        ).start()
        return True

    def check_channel_shell_request(self, channel):
        raise NotImplementedError("the test always uses exec channels")


def main():
    host_key_path, _app = sys.argv[1], sys.argv[2]
    host_key = paramiko.Ed25519Key.from_private_key_file(host_key_path)

    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", 0))
    sock.listen(4)
    print(f"PORT {sock.getsockname()[1]}", flush=True)

    # One session per test process is enough; loop only for robustness.
    while True:
        client, _addr = sock.accept()
        transport = paramiko.Transport(client)
        transport.add_server_key(host_key)
        server = MockServer()
        try:
            transport.start_server(server=server)
            transport.join()
        except (paramiko.SSHException, EOFError) as exc:
            print(f"connection failed: {exc}", file=sys.stderr, flush=True)
            return 1


if __name__ == "__main__":
    sys.exit(main())
