#!/usr/bin/env python3
"""Run a program with a terminal as its standard input, and type ANSWERS into it.

Usage: tty_answer.py ANSWERS PROGRAM [ARG...]

The parity tests in desktop/src/parity.rs run cmail through it, because cmail forward
asks only at a terminal. ANSWERS is typed as given: 'y\n' answers one question yes,
and '' types nothing. The program's output and exit code are passed through. A
program still running after 30 seconds is killed, and this exits 124.
"""
import os
import pty
import subprocess
import sys

TIMEOUT = 30


def main(argv):
    if len(argv) < 3:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    answers, command = argv[1], argv[2:]
    master, slave = pty.openpty()
    try:
        child = subprocess.Popen(command, stdin=slave)
        os.write(master, answers.encode())
        try:
            return child.wait(timeout=TIMEOUT)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
            print(f'tty_answer: {command[0]} was still running after {TIMEOUT} seconds', file=sys.stderr)
            return 124
    finally:
        os.close(slave)
        os.close(master)


if __name__ == '__main__':
    sys.exit(main(sys.argv))
