"""Exercise the unmodified OpenTerMu entry point in a local PTY without network access."""
import argparse
import fcntl
import os
import pty
import select
import struct
import subprocess
import termios
import time
import tempfile
import wave
from pathlib import Path


FIXTURES = Path(__file__).resolve().parent / "fixtures"


def check_raw_error(binary):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 90, 0, 0))
        initial = termios.tcgetattr(slave)
        result = subprocess.run(
            [binary, "run", FIXTURES / "tty.mjs", "raw"],
            stdin=slave, stdout=slave, stderr=subprocess.PIPE, timeout=10,
        )
        assert result.returncode != 0 and b"raw input cleanup" in result.stderr, result.stderr
        assert select.select([master], [], [], 1)[0] and os.read(master, 128) == b"90x32"
        assert termios.tcgetattr(slave) == initial
        print("ok terminal size and raw mode restoration on error", flush=True)
    finally:
        os.close(master)
        os.close(slave)


def check(binary, project, search=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 100, 0, 0))
    initial = termios.tcgetattr(slave)
    entry = [FIXTURES / "search.js", project / "src/index.ts"] if search else ["src/index.ts"]
    proc = subprocess.Popen(
        [binary, "run", "--allow-ffi", *entry],
        cwd=project, stdin=slave, stdout=slave, stderr=slave,
    )

    def expect(text):
        received = bytearray()
        deadline = time.monotonic() + 40
        while text.encode() not in received:
            if time.monotonic() > deadline:
                raise AssertionError(f"missing {text!r}, last output {received[-1000:]!r}")
            if select.select([master], [], [], 0.2)[0]:
                received.extend(os.read(master, 65536))
            elif proc.poll() is not None:
                raise AssertionError(f"early exit, last output {received[-1000:]!r}")
        print("ok", text, flush=True)

    try:
        expect("WusRT song" if search else "Midnight jazz")
        if not search:
            # The initial frame cannot address row 32. Require a real repaint.
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 110, 0, 0))
            expect("\x1b[32;")
        steps = [
            ("a", "Queued"),
            ("2", "Play queue"),
            ("d", "Your queue is empty"),
        ] if search else [
            ("2", "Your queue is empty"),
            ("3", "Select a song to view lyrics"),
            ("?", "Search or paste"),
            ("?", "Select a song to view lyrics"),
            ("/", "Enter search"),
            ("한", "한"),
            ("\x1b", "Midnight jazz"),
        ]
        for key, text in steps + [("q", "\x1b[?1049l")]:
            os.write(master, key.encode())
            expect(text)
        assert proc.wait(timeout=5) == 0
        assert termios.tcgetattr(slave) == initial
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("project", type=Path)
    args = parser.parse_args()
    binary, project = args.binary.resolve(), args.project.resolve()
    check_raw_error(binary)
    denied = subprocess.run(
        [binary, "run", "src/index.ts"], cwd=project, stdin=subprocess.DEVNULL,
        capture_output=True, timeout=40,
    )
    assert denied.returncode != 0 and b"--allow-ffi" in denied.stderr, denied.stderr
    print("ok native renderer requires explicit FFI permission", flush=True)
    check(binary, project)
    check(binary, project, search=True)
    subprocess.run(
        [binary, "run", "--allow-ffi", FIXTURES / "artwork.mjs", project / "src/tui/art.ts"],
        check=True, timeout=40,
    )
    with tempfile.TemporaryDirectory() as tmp:
        sample = Path(tmp) / "silence.wav"
        with wave.open(str(sample), "wb") as audio:
            audio.setparams((1, 2, 8000, 0, "NONE", ""))
            audio.writeframes(bytes(16000))
        subprocess.run(
            [binary, "run", FIXTURES / "playback.js", project / "src/playback/mpv.ts", sample],
            check=True, timeout=15,
        )
        print("ok mpv playback through descriptor 3")
