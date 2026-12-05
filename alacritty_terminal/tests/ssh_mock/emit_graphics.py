#!/usr/bin/env python3
"""The "remote" app of the mock-SSH graphics test.

Runs on the mock server with stdin/stdout on the session PTY. It behaves
like a kitty-graphics client on a machine reached over SSH:

1. Probes the file medium exactly like `kitten icat` does (`a=q,t=f`).
   On a real remote host the named file lives on the remote filesystem,
   which the terminal cannot see; here we approximate that faithfully by
   probing a path that is never created on the terminal's machine. The
   expected outcome is the same error a real SSH session gets.
2. Falls back to direct transmission: a small RGBA image, zlib
   compressed (`o=z`), sent in small chunked (`m=1`) APC strings with
   sleeps between them -- a slow link, as over SSH.
3. Transmits a three-frame animation, trickling frames with sleeps so
   the terminal state machine must hold mid-animation across reads.
4. Leaves plain marker text in the grid so the test can prove ordinary
   terminal output flowed through the session as well.
"""

import base64
import os
import select
import sys
import time
import zlib

try:
    import tty

    tty.setraw(0)  # like a real graphics client: no tty echo of replies
except Exception:  # pragma: no cover - depends on tty availability
    pass


def send(data):
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()


def esc(payload):
    return f"\x1b_G{payload}\x1b\\".encode()


def note(msg):
    send(f"\r\n{msg}\r\n".encode())


def read_reply(timeout=2.0):
    """Read one terminal reply, tolerating the PTY dying (EIO)."""
    try:
        ready, _, _ = select.select([sys.stdin], [], [], timeout)
        if not ready:
            return b""
        return os.read(0, 4096)
    except OSError:
        return b""


def phase1_probe_file_medium():
    # kitten icat probes the file medium by validating a one-pixel image
    # held in a file; over SSH that file is on the remote disk, where the
    # local terminal can never read it. The payload is the base64 of the
    # path: the protocol base64-encodes every payload, paths included.
    remote_only = f"/tmp/ssh-mock-remote-only-{os.getpid()}.png"
    probe = base64.b64encode(remote_only.encode()).decode()
    send(esc(f"a=q,f=24,t=f,s=1,v=1,i=10;{probe}"))
    reply = read_reply()
    if b"OK" in reply:
        note("PROBE-UNEXPECTED: file medium accepted")
    else:
        note(f"REMOTE-NOTE: file medium unavailable over ssh, falling back to direct ({reply!r})")


def phase2_chunked_direct_transmission():
    # 4x2 RGBA, zlib-compressed, base64, then split into short chunks.
    width, height = 4, 2
    rgba = bytes(range(32))
    b64 = base64.b64encode(zlib.compress(rgba)).decode()
    chunks = [b64[i : i + 7] for i in range(0, len(b64), 7)]

    # Control keys go on the first chunk; continuations carry only `m`.
    # Leave `q` at its default so the completed transfer is acknowledged
    # once (`q=1` suppresses OK replies by design).
    send(esc(f"a=T,i=42,f=32,s={width},v={height},o=z,m=1;{chunks[0]}"))
    time.sleep(0.03)
    for index, chunk in enumerate(chunks[1:], start=2):
        last = index == len(chunks)
        send(esc(f"m={'0' if last else '1'};{chunk}"))
        time.sleep(0.03)
    note("PHASE2-DONE: chunked o=z direct transmission")


def phase3_animation_trickle():
    pixels = [bytes([255, 0, 0, 255]), bytes([0, 255, 0, 255]), bytes([0, 0, 255, 255])]

    # The root frame transmits like any image; extra frames append via
    # the `a=f` frame action, naming the frame they land on with `r=n`.
    send(esc(f"a=T,i=7,f=32,s=1,v=1,q=0;{base64.b64encode(pixels[0]).decode()}"))
    time.sleep(0.08)
    send(esc(f"a=f,i=7,r=2,z=50,f=32,s=1,v=1,q=0;{base64.b64encode(pixels[1]).decode()}"))
    time.sleep(0.08)
    send(esc(f"a=f,i=7,r=3,z=50,f=32,s=1,v=1,q=0;{base64.b64encode(pixels[2]).decode()}"))
    time.sleep(0.08)
    # Retime the gapless root frame, then start playback (silent on success).
    send(esc("a=a,i=7,r=1,z=50"))
    send(esc("a=a,i=7,s=3,v=1"))
    note("PHASE3-DONE: animation frames trickled over ssh")


def main():
    try:
        phase1_probe_file_medium()
        phase2_chunked_direct_transmission()
        phase3_animation_trickle()
    except BrokenPipeError:
        pass
    except OSError:
        # The PTY master is gone (session torn down): exit like a shell would.
        pass


if __name__ == "__main__":
    main()
