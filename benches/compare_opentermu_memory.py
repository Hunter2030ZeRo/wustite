"""Measure an unmodified local OpenTerMu in a Linux pseudoterminal."""

import argparse
import csv
import fcntl
import os
from pathlib import Path
import pty
import select
import shutil
import struct
import subprocess
import sys
import termios
import time

from compare_memory import METRICS, environment, memory


def screen(fd, proc, text, settle):
    pending = bytearray()
    deadline = time.monotonic() + 40
    until = None
    while True:
        now = time.monotonic()
        if proc.poll() is not None or now > deadline:
            raise RuntimeError(f"failed waiting for {text!r}: {pending[-500:]!r}")
        if until is not None and now >= until:
            return
        if select.select([fd], [], [], min(0.1, until - now) if until else 0.1)[0]:
            chunk = os.read(fd, 65536)
            if until is None:
                pending.extend(chunk)
                if text in pending:
                    if not settle:
                        return
                    until = time.monotonic() + settle
                del pending[:-65536]


def sample(binary, project):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 100, 0, 0))
        env = dict(environment(), TERM="xterm-256color")
        with subprocess.Popen([binary, "run", "src/index.ts"], cwd=project,
                              stdin=slave, stdout=slave, stderr=slave, env=env) as proc:
            try:
                rows = []
                for key, label, text, settle in [
                    (b"", "home", b"Midnight jazz", 2),
                    (b"2", "queue", b"Your queue is empty", 1),
                    (b"3", "lyrics", b"Select a song to view lyrics", 1),
                ]:
                    if key:
                        os.write(master, key)
                    screen(master, proc, text, settle)
                    tasks = Path(f"/proc/{proc.pid}/task")
                    if any(p.read_text().strip() for p in tasks.glob("*/children") if p.exists()):
                        raise RuntimeError("unexpected child outside the sampled process")
                    rows.append((label, *memory(proc.pid)))
                os.write(master, b"q")
                screen(master, proc, b"\x1b[?1049l", 0)
                if proc.wait(timeout=5) != 0:
                    raise RuntimeError("unclean exit")
                return rows
            finally:
                if proc.poll() is None:
                    proc.kill()
    finally:
        os.close(master)
        os.close(slave)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("--wusrt-before")
    parser.add_argument("--wusrt")
    parser.add_argument("--bun")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    hosts = [(n, Path(shutil.which(p) or p).absolute()) for n, p in
             [("wusrt_before", args.wusrt_before), ("wusrt", args.wusrt), ("bun", args.bun)] if p]
    if not hosts or args.rounds < 1:
        parser.error("select at least one runtime and positive rounds")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["screen", "round", "host", *(f"{m}_kib" for m in METRICS)])
    for r in range(args.rounds):
        k = r % len(hosts)
        for host, binary in hosts[k:] + hosts[:k]:
            for label, *row in sample(binary, args.project):
                writer.writerow([label, r + 1, host, *row])
            sys.stdout.flush()


if __name__ == "__main__":
    main()
