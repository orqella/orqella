#!/usr/bin/env python3
"""Sign a file with minisign, answering a passphrase prompt on a pty.

`minisign -S` reads the secret-key passphrase from `/dev/tty`, so a plain
non-interactive process cannot supply it. GitHub Actions (and containers
without a controlling terminal) can still sign by running minisign on a
pseudo-terminal and forwarding the password from `MINISIGN_PASSWORD`.

The password stays in the environment and is never written to argv. Output is
redacted before it is forwarded to the job log.

Usage:
    MINISIGN_PASSWORD=... minisign-sign.py <secret-key> <file> <trusted-comment>
"""

import os
import pty
import re
import select
import sys
import time

TIMEOUT_SECS = 180


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    key, target, trusted = sys.argv[1:4]
    password = os.environ.pop("MINISIGN_PASSWORD", "").rstrip("\r\n")
    if not password:
        print("MINISIGN_PASSWORD is empty", file=sys.stderr)
        return 2

    args = ["minisign", "-S", "-s", key, "-m", target, "-x", target + ".minisig", "-t", trusted]
    pid, master = pty.fork()
    if pid == 0:
        try:
            os.execvp(args[0], args)
        finally:
            os._exit(127)

    pending = password.encode()
    answered = False
    deadline = time.time() + TIMEOUT_SECS
    captured = bytearray()
    while True:
        if time.time() > deadline:
            os.kill(pid, 9)
            forward(captured, password)
            print("timed out waiting for minisign", file=sys.stderr)
            return 1
        try:
            ready, _, _ = select.select([master], [], [], 1)
        except InterruptedError:
            continue
        if not ready:
            continue
        try:
            chunk = os.read(master, 4096)
        except OSError:
            break
        if not chunk:
            break
        captured.extend(chunk)
        # Minisign 2 includes the signing key's filename in the prompt.
        if not answered and re.search(rb"Password(?: \([^\r\n]*\))?:", captured):
            os.write(master, pending + b"\n")
            answered = True
    os.close(master)
    _, status = os.waitpid(pid, 0)
    forward(captured, password)
    return os.waitstatus_to_exitcode(status)


def forward(output: bytearray, password: str) -> None:
    text = bytes(output).decode("utf-8", "replace")
    if password:
        text = text.replace(password, "***")
    sys.stdout.write(text)
    sys.stdout.flush()


if __name__ == "__main__":
    raise SystemExit(main())
