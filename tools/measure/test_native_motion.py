"""Real-terminal regression test for the animated progress of `wefti build` and `wefti test`.

The test runs the staged binary on a small generated Ninja and CTest project.
Standard error goes to a pseudo-terminal (PTY), so that the binary sees a real terminal.
Standard output goes to a pipe, so that the test can check that it holds no escape sequences.

The assertions look for terminal control sequences and for changes in the live rows.
They also check the state and the count on the result line.
The scene tests check the art size, the art colors, and the step counts of each `WEFTI_PROGRESS` scene.
Set `WEFTI_BIN` to test a binary other than `target/stage/bin/wefti`.
"""

from __future__ import annotations

import bisect
import itertools
import os
import re
import select
import shutil
import subprocess
import tempfile
import threading
import time
import unicodedata
import unittest
from dataclasses import dataclass
from pathlib import Path

if os.name != "nt":
    import fcntl
    import pty
    import struct
    import termios

ROOT = Path(__file__).resolve().parents[2]
WEFTI = Path(os.environ.get("WEFTI_BIN", ROOT / "target/stage/bin/wefti"))
CMAKE = WEFTI.parent / "cmake"
CTEST = WEFTI.parent / "ctest"

ROWS, COLS = 30, 120
TIMEOUT_SECONDS = 90.0

# A redraw moves the cursor or erases text: a carriage return that does not
# start a new line, cursor movement, line or screen erase, cursor hide or show,
# and cursor save or restore.
REDRAW = re.compile(rb"\r(?!\n)|\x1b\[[0-9;]*[ABCDEFGHJKST]|\x1b\[\?25[hl]|\x1b[78]")
SGR = re.compile(rb"\x1b\[([0-9;:]*)m")
ESCAPE = re.compile(rb"\x1b\[[0-9;:?]*[ -/]*[@-~]|\x1b[@-_]")
COLOR_PARAMS = {38, 39, 48, 49, *range(30, 38), *range(40, 48), *range(90, 98), *range(100, 108)}

# Environment variables that can change progress, color, or parallelism.
VOLATILE_ENV = (
    "CI", "CONTINUOUS_INTEGRATION", "GITHUB_ACTIONS", "GITLAB_CI", "BUILDKITE", "CIRCLECI",
    "TRAVIS", "TF_BUILD", "APPVEYOR", "JENKINS_URL", "TEAMCITY_VERSION", "BUILD_NUMBER",
    "NO_COLOR", "CLICOLOR", "CLICOLOR_FORCE", "FORCE_COLOR", "COLUMNS", "LINES",
    "WEFTI_NO_MOTION", "WEFTI_PROGRESS", "WEFTI_THEME", "CMAKE_GENERATOR", "CMAKE_BUILD_PARALLEL_LEVEL",
    "CTEST_PARALLEL_LEVEL", "CTEST_OUTPUT_ON_FAILURE", "CTEST_PROGRESS_OUTPUT",
    "CMAKE_COLOR_DIAGNOSTICS", "NINJA_STATUS",
)

# The full scene is Unicode block art of at most 52 columns and 10 rows.
# The default scene is the cat. Each named scene has its own art.
SCENE_COLS, SCENE_ROWS = 52, 10
SCENES = ("cat", "cabin", "train")
BLOCKS = {*range(0x2580, 0x25A0), *range(0x2800, 0x2900)}
BOX_DRAWING = range(0x2500, 0x2580)
COUNT = re.compile(r"(?<![0-9/])([0-9]+)/([0-9]+)(?![0-9/])")
TOKEN = re.compile(r"\x1b\[([0-9;:?]*)([ -/]*[@-~])|\x1b[@-_]|.", re.S)

# Three slow steps in a fixed chain. No step writes its output, so each run does all three.
SLOW_STEPS = (
    "rule slow\n  command = sleep 1\n  description = Slow step\n"
    "build one: slow\nbuild two: slow one\nbuild three: slow two\ndefault three\n"
)

FAIL_MARKER = "wefti_motion_failure_marker"
FAILING_TEST = "motion_failing_case"

# Two slow steps and two fast steps in a fixed chain, so that `-j 1` gives a fixed order.
CMAKELISTS = f"""\
cmake_minimum_required(VERSION 3.20)
project(Motion NONE)
add_custom_command(OUTPUT fast1.txt
  COMMAND ${{CMAKE_COMMAND}} -E touch fast1.txt)
add_custom_command(OUTPUT slow1.txt
  COMMAND ${{CMAKE_COMMAND}} -E sleep 3
  COMMAND ${{CMAKE_COMMAND}} -E touch slow1.txt
  DEPENDS fast1.txt)
add_custom_command(OUTPUT fast2.txt
  COMMAND ${{CMAKE_COMMAND}} -E touch fast2.txt
  DEPENDS slow1.txt)
add_custom_command(OUTPUT slow2.txt
  COMMAND ${{CMAKE_COMMAND}} -E sleep 3
  COMMAND ${{CMAKE_COMMAND}} -E touch slow2.txt
  DEPENDS fast2.txt)
add_custom_target(steps ALL DEPENDS slow2.txt)
add_custom_target(broken
  COMMAND ${{CMAKE_COMMAND}} -E sleep 2
  COMMAND ${{CMAKE_COMMAND}} -E echo {FAIL_MARKER}
  COMMAND ${{CMAKE_COMMAND}} -E false)
enable_testing()
add_test(NAME motion_fast_case COMMAND ${{CMAKE_COMMAND}} -E true)
add_test(NAME motion_slow_case COMMAND ${{CMAKE_COMMAND}} -E sleep 5)
add_test(NAME {FAILING_TEST} COMMAND ${{CMAKE_COMMAND}} -E false)
"""


@dataclass
class Run:
    """The result of one command with standard error on a PTY."""

    argv: list[str]
    returncode: int
    stdout: bytes
    stderr: bytes
    # Each PTY read as (seconds after start, bytes).
    chunks: list[tuple[float, bytes]]

    def describe(self) -> str:
        return (
            f"argv={self.argv}\nexit={self.returncode}\n"
            f"stdout={self.stdout[-2000:]!r}\nstderr={self.stderr[-2000:]!r}"
        )


def run_on_tty(
    argv: list[str], env: dict[str, str], cwd: Path,
    *, size: tuple[int, int] = (ROWS, COLS), resize: tuple[tuple[bytes, int, int], ...] = (),
) -> Run:
    """Run argv with standard error on a new PTY and standard output on a pipe."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", *size, 0, 0))
    # Keep the bytes as the program writes them: no "\n" to "\r\n" change.
    attrs = termios.tcgetattr(slave)
    attrs[1] &= ~termios.OPOST
    termios.tcsetattr(slave, termios.TCSANOW, attrs)

    def make_controlling_tty() -> None:
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=slave, preexec_fn=make_controlling_tty,
    )
    os.close(slave)
    stdout = bytearray()
    assert proc.stdout is not None
    pipe = proc.stdout
    reader = threading.Thread(target=lambda: stdout.extend(pipe.read()), daemon=True)
    reader.start()

    pending = bytearray()
    start = time.monotonic()
    chunks: list[tuple[float, bytes]] = []
    try:
        while True:
            elapsed = time.monotonic() - start
            if elapsed > TIMEOUT_SECONDS:
                os.killpg(proc.pid, 9)
                proc.wait()
                raise AssertionError(f"timed out after {TIMEOUT_SECONDS} s: {argv}")
            ready, _, _ = select.select([master], [], [], 0.05)
            if ready:
                try:
                    data = os.read(master, 65536)
                except OSError:
                    data = b""
                if not data:
                    break
                chunks.append((elapsed, data))
                if resize:
                    pending.extend(data)
                    marker, rows, cols = resize[0]
                    if marker in pending:
                        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
                        resize = resize[1:]
                        pending.clear()
            elif proc.poll() is not None:
                # The child exited and no more bytes are ready.
                break
    finally:
        os.close(master)
    proc.wait(timeout=TIMEOUT_SECONDS)
    reader.join(timeout=TIMEOUT_SECONDS)
    pipe.close()
    return Run(argv, proc.returncode, bytes(stdout), b"".join(c for _, c in chunks), chunks)


def changing_seconds(run: Run) -> int:
    """Count the whole seconds in which the live rows on standard error show new content.

    A second shows new content if it has two or more different rows, or a row
    that the previous second with rows did not have.
    """
    ends = list(itertools.accumulate(len(data) for _, data in run.chunks))
    rows_by_second: dict[int, set[bytes]] = {}
    start = 0
    for match in [*REDRAW.finditer(run.stderr), None]:
        end = match.start() if match else len(run.stderr)
        text = ESCAPE.sub(b"", run.stderr[start:end]).strip()
        if text:
            arrival = run.chunks[bisect.bisect_right(ends, end - 1)][0]
            rows_by_second.setdefault(int(arrival), set()).add(text)
        if match:
            start = match.end()
    changing, previous = 0, set()
    for second in sorted(rows_by_second):
        rows = rows_by_second[second]
        if len(rows) >= 2 or not rows <= previous:
            changing += 1
        previous = rows
    return changing


def color_sequences(data: bytes) -> list[bytes]:
    """Return each SGR sequence that sets or resets a color."""
    found = []
    for match in SGR.finditer(data):
        params = {int(p) for p in re.split(rb"[;:]", match.group(1)) if p.isdigit()}
        if params & COLOR_PARAMS:
            found.append(match.group(0))
    return found


def visible(run: Run) -> str:
    """Return standard output and standard error without escape sequences."""
    return ESCAPE.sub(b"", run.stdout + run.stderr).decode("utf-8", "replace")


@dataclass(frozen=True)
class Cell:
    """One character on the screen, at its row in the frame and its column, with its colors."""

    row: int
    col: int
    glyph: str
    fg: str
    bg: str


def apply_sgr(params: str, fg: str, bg: str) -> tuple[str, str]:
    """Return the foreground and background colors after one SGR sequence."""
    codes = [int(p) if p.isdigit() else 0 for p in re.split(r"[;:]", params)]
    index = 0
    while index < len(codes):
        code = codes[index]
        index += 1
        if code == 0:
            fg = bg = ""
        elif code in (38, 48) and codes[index:index + 1] == [2]:
            color = "rgb" + ",".join(map(str, codes[index + 1:index + 4]))
            index += 4
            fg, bg = (color, bg) if code == 38 else (fg, color)
        elif code in (38, 48) and codes[index:index + 1] == [5]:
            color = f"256:{codes[index + 1:index + 2]}"
            index += 2
            fg, bg = (color, bg) if code == 38 else (fg, color)
        elif code == 39 or 30 <= code <= 37 or 90 <= code <= 97:
            fg = "" if code == 39 else f"ansi{code}"
        elif code == 49 or 40 <= code <= 47 or 100 <= code <= 107:
            bg = "" if code == 49 else f"ansi{code}"
    return fg, bg


def frames(stderr: bytes) -> list[list[Cell]]:
    """Split standard error at each redraw, and each frame into cells."""
    result = []
    fg = bg = ""
    for segment in REDRAW.split(stderr):
        cells = []
        text = segment.decode("utf-8", "replace")
        for row, line in enumerate(text.replace("\r\n", "\n").split("\n")):
            col = 0
            for match in TOKEN.finditer(line):
                if match.group(2) == "m":
                    fg, bg = apply_sgr(match.group(1), fg, bg)
                elif not match.group(0).startswith("\x1b"):
                    glyph = match.group(0)
                    cells.append(Cell(row, col, glyph, fg, bg))
                    col += 2 if unicodedata.east_asian_width(glyph) in "WF" else 1
        if cells:
            result.append(cells)
    return result


def art_of(frame: list[Cell]) -> list[Cell]:
    """Return the cells of a frame that hold Unicode block art."""
    return [cell for cell in frame if ord(cell.glyph) in BLOCKS]


def frame_text(frame: list[Cell]) -> str:
    rows: dict[int, list[str]] = {}
    for cell in frame:
        rows.setdefault(cell.row, []).append(cell.glyph)
    return "\n".join("".join(rows[row]) for row in sorted(rows))


def staged_tools_missing() -> str | None:
    for tool in (WEFTI, CMAKE, CTEST):
        if not (tool.is_file() and os.access(tool, os.X_OK)):
            return f"{tool} is not staged. Run scripts/stage.sh."
    if shutil.which("ninja") is None:
        return "ninja is not on PATH."
    return None


@unittest.skipIf(os.name == "nt", "The PTY test needs a POSIX terminal.")
class NativeMotionTest(unittest.TestCase):
    """Drive the real binary through a PTY and check the live progress rows."""

    @classmethod
    def setUpClass(cls) -> None:
        reason = staged_tools_missing()
        if reason:
            raise unittest.SkipTest(reason)
        cls._tmp = tempfile.TemporaryDirectory(prefix="wefti-motion-")
        cls.root = Path(cls._tmp.name).resolve()
        cls.src = cls.root / "src"
        cls.bld = cls.root / "bld"
        cls.src.mkdir()
        (cls.src / "CMakeLists.txt").write_text(CMAKELISTS, encoding="utf-8")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def env(self, **extra: str) -> dict[str, str]:
        """Return an environment in which motion is on, plus the extra variables."""
        env = {k: v for k, v in os.environ.items() if k not in VOLATILE_ENV}
        env["TERM"] = "xterm-256color"
        env.update(extra)
        return env

    def fresh_build_dir(self) -> None:
        """Configure an empty build directory at the same path each time."""
        shutil.rmtree(self.bld, ignore_errors=True)
        done = subprocess.run(
            [str(CMAKE), "-S", str(self.src), "-B", str(self.bld), "-G", "Ninja"],
            cwd=self.root, env=self.env(), capture_output=True, timeout=TIMEOUT_SECONDS,
        )
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)

    def build(self, *args: str, env: dict[str, str] | None = None, target: str | None = None) -> Run:
        self.fresh_build_dir()
        argv = [str(WEFTI), "build", str(self.bld), *([target] if target else []), "-j", "1", *args]
        return run_on_tty(argv, env or self.env(), self.root)

    def run_tests(self, *args: str, env: dict[str, str] | None = None) -> Run:
        self.fresh_build_dir()
        argv = [str(WEFTI), "test", str(self.bld), "-j", "1", *args]
        return run_on_tty(argv, env or self.env(), self.root)

    def assert_clean_stdout(self, run: Run) -> None:
        self.assertNotIn(b"\x1b", run.stdout, run.describe())

    def assert_animates(self, run: Run) -> None:
        """Check that the live rows change on standard error while a slow step runs."""
        self.assertIsNotNone(REDRAW.search(run.stderr), f"no redraw on stderr\n{run.describe()}")
        # The slow work takes 5 s or more. The rows must change while it runs, not
        # only between steps and not in one burst after each step. The margin
        # permits a renderer that waits about 1 s before it shows a row.
        self.assertGreaterEqual(changing_seconds(run), 4, run.describe())

    def assert_no_redraw(self, run: Run) -> None:
        self.assertIsNone(REDRAW.search(run.stderr), f"unexpected redraw\n{run.describe()}")
        self.assert_clean_stdout(run)

    def test_terminal_stdout_stays_plain_when_stderr_is_redirected(self) -> None:
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(
            "rule fast\n  command = true\n  description = First step\nbuild first: fast\n",
            encoding="utf-8",
        )
        master, slave = pty.openpty()
        try:
            run = subprocess.run(
                [str(WEFTI), "build", str(self.bld)], cwd=self.root, env=self.env(),
                stdout=slave, stderr=subprocess.PIPE, timeout=TIMEOUT_SECONDS,
            )
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertFalse(run.stderr)
            self.assertTrue(select.select([master], [], [], 1)[0])
            output = os.read(master, 4096)
            self.assertIn(b"First step", output)
            self.assertNotIn(b"\x1b", output)
        finally:
            os.close(slave)
            os.close(master)

    def test_console_command_owns_the_terminal_and_motion_resumes(self) -> None:
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(
            "rule interactive\n"
            "  command = printf 'prompt:' >&2 && sleep 1 && printf 'answer\\n' >&2\n"
            "  description = Interactive step\n"
            "  pool = console\n"
            "rule slow\n"
            "  command = sleep 1\n"
            "  description = Background step\n"
            "build before: slow\n"
            "build console: interactive before\n"
            "build after: slow console\n"
            "default after\n",
            encoding="utf-8",
        )
        argv = [str(WEFTI), "build", str(self.bld), "-j", "1"]
        run = run_on_tty(argv, self.env(), self.root)
        self.assertEqual(run.returncode, 0, run.describe())
        before, prompt, after = run.stderr.partition(b"prompt:answer\n")
        self.assertTrue(prompt, run.describe())
        self.assertIsNotNone(REDRAW.search(before), run.describe())
        self.assertIsNotNone(REDRAW.search(after), run.describe())
        self.assertIn(b"0/3", before)
        self.assertIn(b"2/3", after)
        self.assertIn(b"3/3", after)
        self.assert_clean_stdout(run)

    def test_dry_run_does_not_draw(self) -> None:
        run = self.build("-n")
        self.assertEqual(run.returncode, 0, run.describe())
        self.assert_no_redraw(run)

    def test_build_animates_on_stderr_only(self) -> None:
        run = self.build()
        self.assertEqual(run.returncode, 0, run.describe())
        self.assert_animates(run)
        self.assert_clean_stdout(run)

    def test_test_animates_on_stderr_only(self) -> None:
        run = self.run_tests("-E", FAILING_TEST)
        self.assertEqual(run.returncode, 0, run.describe())
        self.assert_animates(run)
        self.assert_clean_stdout(run)

    def test_no_redraw_when_motion_is_off(self) -> None:
        modes = {
            "TERM=dumb": ([], self.env(TERM="dumb")),
            "CI=true": ([], self.env(CI="true")),
            "--no-motion": (["--no-motion"], self.env()),
            "WEFTI_NO_MOTION=1": ([], self.env(WEFTI_NO_MOTION="1")),
        }
        for name, (args, env) in modes.items():
            with self.subTest(mode=name, command="build"):
                run = self.build(*args, env=env)
                self.assertEqual(run.returncode, 0, run.describe())
                self.assert_no_redraw(run)
            with self.subTest(mode=name, command="test"):
                run = self.run_tests("-E", FAILING_TEST, *args, env=env)
                self.assertEqual(run.returncode, 0, run.describe())
                self.assert_no_redraw(run)

    def test_build_stdout_is_the_same_with_and_without_motion(self) -> None:
        moving = self.build()
        self.assertEqual(moving.returncode, 0, moving.describe())
        still = {
            "--no-motion": self.build("--no-motion"),
            "WEFTI_NO_MOTION=1": self.build(env=self.env(WEFTI_NO_MOTION="1")),
            "TERM=dumb": self.build(env=self.env(TERM="dumb")),
        }
        for name, run in still.items():
            with self.subTest(mode=name):
                self.assertEqual(run.returncode, 0, run.describe())
                self.assertEqual(moving.stdout, run.stdout, f"{moving.describe()}\n---\n{run.describe()}")

    def test_no_color_removes_ansi_color(self) -> None:
        runs = {
            "build": self.build(env=self.env(NO_COLOR="1")),
            "failing build": self.build(env=self.env(NO_COLOR="1"), target="broken"),
            "test": self.run_tests(env=self.env(NO_COLOR="1")),
        }
        for name, run in runs.items():
            with self.subTest(command=name):
                found = color_sequences(run.stdout + run.stderr)
                self.assertEqual(found, [], run.describe())
                self.assert_clean_stdout(run)

    def test_failure_output_is_kept(self) -> None:
        moving = self.build(target="broken")
        still = self.build("--no-motion", target="broken")
        for name, run in {"motion": moving, "--no-motion": still}.items():
            with self.subTest(mode=name):
                self.assertNotEqual(run.returncode, 0, run.describe())
                self.assertIn(FAIL_MARKER, visible(run), run.describe())
                self.assert_clean_stdout(run)
        self.assertEqual(moving.stdout, still.stdout, f"{moving.describe()}\n---\n{still.describe()}")

        failed = self.run_tests()
        self.assertNotEqual(failed.returncode, 0, failed.describe())
        self.assertIn(FAILING_TEST, visible(failed), failed.describe())
        self.assert_clean_stdout(failed)

    def scene_run(self, progress: str | None) -> Run:
        """Run the three slow steps in a truecolor terminal with the given scene."""
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(SLOW_STEPS, encoding="utf-8")
        extra = {"COLORTERM": "truecolor", "LC_ALL": "en_US.UTF-8", "WEFTI_THEME": "dark"}
        if progress is not None:
            extra["WEFTI_PROGRESS"] = progress
        argv = [str(WEFTI), "build", str(self.bld), "-j", "1"]
        return run_on_tty(argv, self.env(**extra), self.root)

    def check_scene(self, run: Run, frame: list[Cell]) -> tuple[int, int]:
        """Check one full-scene frame. Return its finished-step count and its art width."""
        art = art_of(frame)
        top, left = min(c.row for c in art), min(c.col for c in art)
        height = max(c.row for c in art) - top + 1
        width = max(c.col for c in art) - left + 1
        text = frame_text(frame)
        self.assertLessEqual(height, SCENE_ROWS, f"{text}\n{run.describe()}")
        self.assertLessEqual(width, SCENE_COLS, f"{text}\n{run.describe()}")
        plain = [c for c in art if not c.fg.startswith("rgb")]
        self.assertEqual(plain, [], f"art without truecolor\n{text}")
        rail = sum(1 for c in frame if ord(c.glyph) in BOX_DRAWING)
        self.assertGreaterEqual(rail, 8, f"no rail\n{text}")
        counts = {(int(d), int(t)) for d, t in COUNT.findall(text)}
        self.assertEqual(len(counts), 1, f"one count expected\n{text}")
        ((done, total),) = counts
        self.assertEqual(total, 3, text)
        return done, width

    def test_progress_scenes_have_distinct_art_and_real_counts(self) -> None:
        names = (None, *SCENES)
        runs = {name: self.scene_run(name) for name in names}
        grids: dict[str | None, set[frozenset[Cell]]] = {}
        for name, run in runs.items():
            # A full scene has art on half or more of its rows. The small perch has 2 rows.
            scenes = [
                f for f in frames(run.stderr)
                if len({c.row for c in art_of(f)}) >= SCENE_ROWS // 2
            ]
            grids[name] = set()
            for frame in scenes:
                art = art_of(frame)
                top, left = min(c.row for c in art), min(c.col for c in art)
                grids[name].add(frozenset(
                    Cell(c.row - top, c.col - left, c.glyph, c.fg, c.bg) for c in art
                ))
            with self.subTest(progress=name or "default"):
                self.assertEqual(run.returncode, 0, run.describe())
                self.assert_clean_stdout(run)
                self.assertTrue(scenes, f"no full scene\n{run.describe()}")
                checked = [self.check_scene(run, frame) for frame in scenes]
                shown = [done for done, _ in checked]
                # An early frame can show less art. The widest frame shows the whole scene.
                self.assertGreaterEqual(max(w for _, w in checked), SCENE_COLS * 3 // 4)
                self.assertEqual(shown, sorted(shown), "the count must not go back")
                self.assertLessEqual({0, 1, 2}, set(shown), shown)
                self.assertLessEqual(max(shown), 3, shown)
        for first, second in itertools.combinations(SCENES, 2):
            with self.subTest(pair=f"{first}/{second}"):
                self.assertTrue(grids[first] and grids[second])
                shared = len(grids[first] & grids[second])
                self.assertEqual(shared, 0, "frames with the same art in both scenes")
        for name, run in runs.items():
            with self.subTest(stdout=name or "default"):
                self.assertEqual(runs[None].stdout, run.stdout)

    def test_weaver_resizes_during_a_live_build(self) -> None:
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(SLOW_STEPS, encoding="utf-8")
        argv = [str(WEFTI), "build", str(self.bld), "-j", "1"]
        run = run_on_tty(
            argv, self.env(WEFTI_PROGRESS="weaver", NO_COLOR="1", LC_ALL="en_US.UTF-8"),
            self.root, resize=((b"0/3", 6, 28), (b"1/3", 3, 19), (b"2/3", ROWS, COLS)),
        )
        self.assertEqual(run.returncode, 0, run.describe())
        self.assert_clean_stdout(run)
        self.assertFalse(color_sequences(run.stderr))
        live = [f for f in frames(run.stderr) if "running" in frame_text(f)]
        self.assertTrue(any(len({c.row for c in art_of(f)}) > 2 for f in live))
        self.assertTrue(any("1/3" in frame_text(f) and max(c.row for c in f) == 3 for f in live))
        self.assertTrue(any(frame_text(f) == "Build running  2/3" for f in live))
        self.assertTrue(any("2/3" in frame_text(f) and max(c.row for c in f) == 12 for f in live))
        self.assertTrue(run.stderr.endswith("=(^)> (•▾•)  Build done  3/3\n".encode()), run.describe())

    def test_ascii_failure_retains_the_partial_count_and_output(self) -> None:
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(
            "rule slow\n  command = sleep 1 && echo diagnostic && false\n"
            "  description = Compile 混合\n"
            "build one: slow\nbuild two: slow one\nbuild three: slow two\ndefault three\n",
            encoding="utf-8",
        )
        argv = [str(WEFTI), "build", str(self.bld), "-j", "1"]
        modes = [self.env(WEFTI_PROGRESS="ascii"), self.env(LC_ALL="C", WEFTI_PROGRESS="cat")]
        for env in modes:
            with self.subTest(scene=env["WEFTI_PROGRESS"]):
                run = run_on_tty(argv, {**env, "NO_COLOR": "1"}, self.root, size=(8, 33))
                self.assertNotEqual(run.returncode, 0, run.describe())
                self.assert_clean_stdout(run)
                self.assertIn(b"diagnostic", run.stdout)
                self.assertIn("混合".encode(), run.stdout)
                self.assertTrue(run.stderr.isascii(), run.describe())
                self.assertFalse(color_sequences(run.stderr))
                self.assertIn(b"Build running  0/3", run.stderr)
                self.assertTrue(run.stderr.endswith(b"Build failed  1/3\n"), run.describe())
                self.assertNotIn(b"100%", run.stderr)

    def test_progress_scenes_stay_out_of_pipes(self) -> None:
        self.fresh_build_dir()
        (self.bld / "build.ninja").write_text(
            "rule slow\n  command = sleep 1\n  description = Slow step\nbuild one: slow\n",
            encoding="utf-8",
        )
        argv = [str(WEFTI), "build", str(self.bld), "-j", "1"]
        outputs = {}
        for name in SCENES:
            with self.subTest(progress=name):
                env = self.env(COLORTERM="truecolor", WEFTI_PROGRESS=name)
                done = subprocess.run(
                    argv, cwd=self.root, env=env, capture_output=True, timeout=TIMEOUT_SECONDS,
                )
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                for stream in (done.stdout, done.stderr):
                    self.assertNotIn(b"\x1b", stream)
                    text = stream.decode("utf-8", "replace")
                    self.assertFalse([c for c in text if ord(c) in BLOCKS], text)
                outputs[name] = (done.stdout, done.stderr)
        self.assertEqual(len(set(outputs.values())), 1, outputs)

    def test_compatibility_mode_is_untouched(self) -> None:
        commands = {
            "cmake --build": [str(CMAKE), "--build", str(self.bld), "-j", "1"],
            "ctest": [str(CTEST), "--test-dir", str(self.bld), "-j", "1", "-E", FAILING_TEST],
        }
        digits = re.compile(rb"[0-9]+")
        for name, argv in commands.items():
            with self.subTest(command=name):
                self.fresh_build_dir()
                default = run_on_tty(argv, self.env(), self.root)
                self.fresh_build_dir()
                off = run_on_tty(argv, self.env(WEFTI_NO_MOTION="1"), self.root)
                for run in (default, off):
                    self.assertEqual(run.returncode, 0, run.describe())
                    self.assert_no_redraw(run)
                # Times change from run to run, so compare without digits.
                self.assertEqual(digits.sub(b"#", default.stdout), digits.sub(b"#", off.stdout))
                self.assertEqual(digits.sub(b"#", default.stderr), digits.sub(b"#", off.stderr))


if __name__ == "__main__":
    unittest.main()
