#!/usr/bin/env python3
"""Tier 6 (TESTING.md): real `magpie contribute` tasks against a real stack.

Each case is selectable with `--cases` (default: every M case):

- `M-1` `games`: the result lands and is credited.
- `M-2` `game_pairs`: pairs are counted (the pentanomial invariants are
  enforced by the server's plausibility checks on every accepted result).
- `M-3` `opening_rack`, static and simming: a best move per rack, and the
  simulated statistics (win%, per-ply stats) are stored, not just move, score
  and equity. The static player asks for a wordmap, so its job waits for the
  derived-file builder, and MAGPIE builds its own copy and finds it agrees.
- `M-4` `leave_generation`: full-rack occurrences are staged, a merge folds
  them into the generation's progress -- every reported rack, blank racks
  included, matching a rack of the universe -- and nothing is written into
  MAGPIE's data directory. Real English, so creating the job seeds a 3.2M-rack
  universe: the slow one.
- `M-5` A worker whose data does not match the job's digests, for a file the
  server cannot send it, declines with `missing_data`, the gap reaches
  `worker_data_gaps`, and nothing is stored. (From MAGPIE 0.2.0 the file is
  the job's leaves with their object taken off the row; before it, the letter
  distribution, which that MAGPIE could not fetch.)
- `M-6` A worker below a job's version floor never runs it. The real server
  filters on the floor before dispatching, so the worker is told
  `magpie_too_old` and claims nothing; and against a server that hands the job
  out anyway (a proxy raising the floor on the way back), MAGPIE declines it
  with `magpie_version`.
- `M-7` `capture_positions` on a real game stores positions whose CGP loads
  back into MAGPIE.
- `M-9` Two contributors at once: every task has its own seed, the seeds tile
  the space with no gap, and each worker's claims are its own.
- `M-10` The rack info table is retired. A job whose players have `use_rit`
  stored, and a wordmap, queues the wordmap alone, and a real contributor
  plays it without building a table. Passes on a MAGPIE that still has the
  table and on one that has dropped it. Runs on MAGPIE's two-letter test
  distribution (`CSW21_ab`, `english_ab`), imported from a tarball this script
  serves as a GitHub stand-in.
- `M-11` A worker whose wordmap does not match the hash the server recorded
  declines with `derived_mismatch`, and both digests reach
  `worker_data_gaps`.
- `M-12` Players that solve their endgames and pre-endgames.
- `M-13` The word info table is retired. A job whose player has `use_wit`
  stored queues no build and is dispatched at once, with no build run, and a
  real contributor plays it without building a table. Passes on a MAGPIE that still has the
  table and on one that has dropped it. On the two-letter data, like M-10.
- `M-14` A game-pairs job keeping first divergences stores, from each pair
  that diverged, both games' positions at one turn of one position, each with
  that player's own best move, and nothing from pairs played identically.
- `M-15` An opening-rack job seeking a consensus, with a real simmer on the
  two-letter data: it covers its eight racks, then reissues them -- as lists,
  from seeds past the end of the space -- until each is settled, and
  completes once all are; every rack has at least its fewest analyses, and
  every reissue ranks only its candidates. Skipped below MAGPIE 0.1.5.
- `M-17` A worker at 24 threads runs a job whose players solve: each of its
  24 concurrent games gives its solves one thread. Given every thread each,
  as before, the solves needed 24 + 24 x 24 move generators of a pool of 512,
  and magpie exited.

- `M-21` A PlayChooser player and a simmer that steers its inferences, run by a
  worker with none of the data tables their job pins and no opening book: it
  fetches the tables, simulates the first move, and what each player searched
  is stored, its inferences' leaves in order of their share. Skipped below
  MAGPIE 0.3.0.
- `M-20` A worker whose letter distribution and leaves are not the ones the
  job pins fetches both from the server, into a directory of its own inside
  its data directory, and plays: its own files are untouched, the fetched
  ones have the pinned digests, nothing is declined, and a second run fetches
  nothing. Skipped below MAGPIE 0.2.0.

And one case that is not a test: `capture` runs one job of each type through
`scripts/capture_contract.py`'s recording proxy and writes the contract
fixtures into `--capture-out` (TESTING.md, "4. Contract").

Expects the compose stack (`postgres`, `minio`, `backend`) to be up, with
MAIL_BACKEND=console, and a built MAGPIE whose `data/` is a real
`download_data.sh` install. Seeding reuses `scripts/seed.py`, so the admin,
the input-data import and the player configs go through the real API.

    docker compose up -d --build --wait postgres minio minio-init backend
    python3 scripts/e2e_magpie.py --magpie ../MAGPIE/bin/magpie --magpie-root ../MAGPIE

On a machine without the images, `scripts/e2e_magpie_native.sh` brings up the
same stack natively and runs this against it.

`M-10` and `capture` need the backend's GITHUB_API_URL and GITHUB_RAW_URL to
point at `http://<host>:<--github-fixture-port>/api` and `/raw`: this script
serves the small tarball there, and forwards every other request to GitHub.
Without that they fail, naming the setting.

Only for a disposable stack: it creates and activates jobs, and deactivates
every job it did not create. Each case deletes the jobs it made and the
directories its workers used.
"""

import argparse
import hashlib
import io
import json
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Callable, Dict, List, Optional

import requests

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capture_contract  # noqa: E402
import seed  # noqa: E402

# A case over this is a failure, not a slow pass.
CASE_TIMEOUT = 600

# The small input data M-10 and the leave-generation capture run on: MAGPIE's
# own two-letter test lexicon and distribution. Served from a tarball under a
# date no real MAGPIE-DATA release has, at a ref only the stand-in resolves.
SMALL_DATE = "20000101"
SMALL_REF = "two-letter"
SMALL_SHA = "7133e6a2b0c0ffee00000000000000000000ab01"
SMALL_FILES = (
    ("lexica/CSW21_ab.kwg", "testdata/lexica/CSW21_ab.kwg"),
    ("lexica/CSW21_ab.klv2", "testdata/lexica/CSW21_ab.klv2"),
    ("letterdistributions/english_ab.csv", "testdata/letterdistributions/english_ab.csv"),
)

# What MAGPIE prints when a task did not go through. It exits 0 even when it
# gives up after repeated failures, so the output is checked too.
FAILURE_SIGNS = ("task failed", "rejected the result", "gave up", "declining this task",
                 "declining a job", "Cannot contribute")
# What a finished task's line says it took: "[14:03:07] finished task #3: dev
# pairs in 2m 13s (5 started, 4 completed)".
FINISHED_LINE = re.compile(
    r"finished task #\d+: .* in \d+[dhms]( \d+[dhms])* \(\d+ started, \d+ completed\)")


def log(message: str) -> None:
    print(f"[e2e] {message}", flush=True)


class Failure(RuntimeError):
    pass


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise Failure(message)


def magpie_version(ctx: "Context") -> str:
    """The version the binary under test reports, from `magpie builders`.

    MAGPIE prints a line about its tables at startup, so this takes the last
    line that parses.

    The binary's path is resolved first: it is given relative to where the
    script was started, and the command runs from the MAGPIE checkout.
    """
    output = subprocess.run([str(ctx.args.magpie.resolve()), "builders"],
                            cwd=ctx.args.magpie_root,
                            capture_output=True, text=True, timeout=60).stdout
    for line in reversed(output.splitlines()):
        try:
            return json.loads(line)["magpie_version"]
        except (ValueError, KeyError, TypeError):
            continue
    raise Failure(f"magpie builders printed no version:\n{output}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


# --- a GitHub stand-in for the small tarball --------------------------------


def small_tarball(magpie_root: Path) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for inside, source in SMALL_FILES:
            path = magpie_root / source
            if not path.is_file():
                raise Failure(f"no {path}: the MAGPIE checkout's testdata is needed "
                              "(its download_data.sh installs it)")
            archive.add(str(path), arcname=f"data/{inside}")
    return buffer.getvalue()


class GitHubStandIn(ThreadingHTTPServer):
    """Answers the two GitHub calls an input-data import makes.

    `SMALL_REF`, a branch, resolves to `SMALL_SHA`, whose tarball is served from memory.
    Everything else is GitHub's: a ref resolution is forwarded (with the
    backend's token, if it sent one) and a tarball download redirected, so the
    real MAGPIE-DATA import the other cases rely on is still the real one.
    """

    daemon_threads = True

    def __init__(self, listen, tarball: bytes):
        self.tarball = tarball
        super().__init__(listen, _GitHubHandler)
        threading.Thread(target=self.serve_forever, daemon=True).start()


class _GitHubHandler(BaseHTTPRequestHandler):
    server: GitHubStandIn

    def log_message(self, *_args) -> None:
        pass

    def _send(self, status: int, body: bytes, headers=()) -> None:
        self.send_response(status)
        for key, value in headers:
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        if self.path.startswith("/api/"):
            rest = self.path[len("/api"):]
            if re.fullmatch(r"/repos/[^/]+/[^/]+/git/ref/heads/" + SMALL_REF, rest):
                return self._send(200, json.dumps(
                    {"ref": "refs/heads/" + SMALL_REF,
                     "object": {"sha": SMALL_SHA, "type": "commit"}}).encode())
            headers = {k: v for k, v in self.headers.items()
                       if k.lower() in ("accept", "authorization", "user-agent")}
            request = urllib.request.Request("https://api.github.com" + rest, headers=headers)
            try:
                with urllib.request.urlopen(request, timeout=60) as answer:
                    status, body, answer_headers = answer.status, answer.read(), answer.headers
            except urllib.error.HTTPError as err:
                status, body, answer_headers = err.code, err.read(), err.headers
            except urllib.error.URLError as err:
                return self._send(502, f"cannot reach GitHub: {err}".encode())
            passed = [(k, v) for k, v in answer_headers.items()
                      if k.lower().startswith("x-ratelimit") or k.lower() == "content-type"]
            return self._send(status, body, passed)
        if self.path.startswith("/raw/"):
            rest = self.path[len("/raw"):]
            parts = rest.split("/")
            if len(parts) > 3 and parts[3] == SMALL_SHA:
                if parts[-1] == f"data-{SMALL_DATE}.tgz":
                    return self._send(200, self.server.tarball)
                return self._send(404, b"not found")
            return self._send(302, b"", [("Location", "https://raw.githubusercontent.com" + rest)])
        self._send(404, b"not found")


# --- the run's shared state -------------------------------------------------


class Context:
    def __init__(self, args, client: seed.Client, seed_args):
        self.args = args
        self.client = client
        self.seed_args = seed_args
        self.data: Dict[str, str] = {}
        self.winpct: Optional[str] = None
        self.deadline = time.time() + CASE_TIMEOUT

    def remaining(self) -> float:
        left = self.deadline - time.time()
        if left <= 0:
            raise Failure(f"the case ran past its {CASE_TIMEOUT}s limit")
        return left

    def psql(self, sql: str) -> str:
        return seed.psql(self.args.compose_service, sql)

    def get(self, path: str, what: str):
        return self.client.json(self.client.get(path), what)

    def post(self, path: str, what: str, body: Optional[dict] = None):
        return self.client.json(self.client.post(path, body), what)

    def delete(self, path: str, what: str) -> None:
        response = self.client.session.delete(f"{self.client.api}{path}",
                                              headers=self.client._headers(), timeout=120)
        self.client.json(response, what)


def create_player(ctx: Context, data: dict, name: str, body: dict) -> str:
    for existing in ctx.get("/api/admin/player-configs", "list player configs"):
        if existing["name"] == name:
            return existing["id"]
    created = ctx.post("/api/admin/player-configs", f"create player config {name}", {
        "name": name, "recorder_type": "best", "sort_strategy": "equity",
        "kwg_id": data["kwg"], "klv_id": data["klv"], "num_plays_recorded": 5,
        **body,
    })
    return created["id"]


def ranked_moves(job_id_results: list) -> int:
    """How many moves the busiest rack in a results page came back with."""
    return max((r["num_moves"] for r in job_id_results), default=0)


def deactivate_everything(ctx: Context) -> None:
    """Every active job to 0%, in one allocation change."""
    page = ctx.get("/api/jobs?status=active&per_page=100", "list jobs")
    rows = [{"job_id": job["id"], "allocation": 0} for job in page["items"]]
    if rows:
        ctx.client.json(ctx.client.put("/api/admin/jobs/allocations", {"allocations": rows}),
                        "deactivate jobs")


def create_and_activate(ctx: Context, data: dict, body: dict) -> str:
    # Leave generation seeds every full rack at creation, which takes longer
    # than seed.Client's default request timeout.
    started = time.time()
    response = ctx.client.session.post(
        f"{ctx.client.api}/api/admin/jobs",
        json={"title": f"tier 6 {body['job_type'].replace('_', ' ')}", "variant": "classic",
              "letterdist_id": data["letterdist"], "layout_id": data["layout"], **body},
        headers=ctx.client._headers(), timeout=1800,
    )
    job_id = ctx.client.json(response, f"create {body['job_type']} job")["jobs"][0]["id"]
    ctx.client.allocate(job_id, 100)
    log(f"created and activated {body['job_type']} job {job_id} "
        f"in {time.time() - started:.1f}s")
    return job_id


def delete_job(ctx: Context, job_id: str) -> None:
    ctx.delete(f"/api/admin/jobs/{job_id}", "delete job")


def build_derived(ctx: Context) -> None:
    """Drains the derived-file build queue once, as the scheduled task does.

    A job whose players ask for a wordmap is not dispatched
    until the server has built its reference copy and recorded the hash, and
    nothing in the compose stack does that on its own.
    """
    started = time.time()
    run = subprocess.run(
        ["docker", "compose", "run", "--rm", "--build", "derived-builder"],
        cwd=seed.REPO_ROOT, stdin=subprocess.DEVNULL, capture_output=True, text=True,
        timeout=min(1800, ctx.remaining()),
    )
    output = run.stdout + run.stderr
    expect(run.returncode == 0, f"the derived-file builder failed:\n{output[-3000:]}")
    unbuilt = ctx.psql("SELECT COUNT(*) FROM derived_data WHERE state <> 'built'")
    expect(unbuilt == "0", f"{unbuilt} derived files are still not built:\n{output[-3000:]}")
    log(f"derived files built in {time.time() - started:.0f}s")


def completed_claims(ctx: Context, job_id: str) -> int:
    return int(ctx.psql(
        "SELECT COUNT(*) FROM task_claims c JOIN tasks t ON t.id = c.task_id "
        f"WHERE t.job_id = '{job_id}' AND c.state = 'completed'"))


def claim_states(ctx: Context, job_id: str) -> List[str]:
    rows = ctx.psql(
        "SELECT c.state FROM task_claims c JOIN tasks t ON t.id = c.task_id "
        f"WHERE t.job_id = '{job_id}' ORDER BY c.claimed_at")
    return rows.split("\n") if rows else []


def decline_reasons(ctx: Context, job_id: str) -> List[str]:
    rows = ctx.psql("SELECT reason FROM audit_log WHERE action = 'task.declined' "
                    f"AND job_id = '{job_id}' ORDER BY id")
    return rows.split("\n") if rows else []


def data_gaps(ctx: Context, job_id: str) -> List[List[str]]:
    rows = ctx.psql("SELECT role, name, expected, COALESCE(actual, '') FROM worker_data_gaps "
                    f"WHERE job_id = '{job_id}' ORDER BY reported_at")
    return [row.split("|") for row in rows.split("\n")] if rows else []


def stored_results(ctx: Context, job_id: str) -> int:
    return int(ctx.psql(
        f"SELECT (SELECT COUNT(*) FROM game_results WHERE job_id = '{job_id}') "
        f"     + (SELECT COUNT(*) FROM position_analysis_records WHERE job_id = '{job_id}')"))


# --- contributors -----------------------------------------------------------


def link_tree(source: Path, target: Path, skip: Callable[[Path], bool]) -> None:
    """`target` as a directory of symlinks to `source`'s files, less `skip`."""
    target.mkdir(parents=True, exist_ok=True)
    for entry in sorted(source.iterdir()):
        if skip(entry):
            continue
        if entry.is_dir():
            link_tree(entry, target / entry.name, skip)
        else:
            (target / entry.name).symlink_to(entry.resolve())


def derived_file(path: Path) -> bool:
    # Anything a worker builds or fetches for itself: a wordmap, a rack info
    # table, a word info table, leave generation's outputs, and the pinned
    # input files a contribute run fetched into `data/birdtest/` (which an
    # install whose own files are not the server's has, after any run).
    return (path.name.endswith((".wmp", ".rit", ".wit", "_report.txt"))
            or "_gen_" in path.name
            or (path.name == "birdtest" and path.is_dir()))


class Worker:
    """One `magpie contribute` identity in a directory of its own.

    Its data directory is its own too, unless `shared_data`: symlinks to the
    MAGPIE install's input files, and none of its derived ones, so whatever the
    worker builds lands here and is checked here rather than in -- or against
    -- the checkout.
    """

    def __init__(self, ctx: Context, name: str, *, small: bool = False,
                 altered: Optional[Dict[str, bytes]] = None, shared_data: bool = False,
                 threads: Optional[int] = None):
        self.ctx = ctx
        self.threads = threads or ctx.args.threads
        # More `contribute.txt` lines, e.g. a `diskreserve` (M-19).
        self.settings: List[str] = []
        self.dir = ctx.args.workdir.resolve() / name
        shutil.rmtree(self.dir, ignore_errors=True)
        self.dir.mkdir(parents=True)
        data = self.dir / "data"
        install = (ctx.args.magpie_root / "data").resolve()
        if shared_data:
            data.symlink_to(install)
        else:
            link_tree(install, data, derived_file)
        if small:
            for inside, source in SMALL_FILES:
                target = data / inside
                if target.exists() or target.is_symlink():
                    target.unlink()
                shutil.copyfile(ctx.args.magpie_root / source, target)
        for inside, extra in (altered or {}).items():
            target = data / inside
            original = target.read_bytes()
            target.unlink()
            target.write_bytes(original + extra)
        self.data = data

    def _settings(self, server: Optional[str], tasks: int) -> None:
        # The identity the server minted on the first run is kept: MAGPIE
        # appends `uuid` to this file, and a rewrite without it would make
        # every run a new anonymous worker.
        path = self.dir / "contribute.txt"
        kept = []
        if path.exists():
            kept = [line for line in path.read_text().splitlines() if line.startswith("uuid ")]
        lines = [f"server {server or self.ctx.args.api}", f"threads {self.threads}",
                 f"maxtasks {tasks}", "idlewait 2", *self.settings, *kept]
        path.write_text("\n".join(lines) + "\n")

    def uuid(self) -> Optional[str]:
        for line in (self.dir / "contribute.txt").read_text().splitlines():
            if line.startswith("uuid "):
                return line.split()[1]
        return None

    def start(self, tasks: int, server: Optional[str] = None) -> subprocess.Popen:
        self._settings(server, tasks)
        # No stdin: given an open one, magpie waits on it after the command
        # finishes instead of exiting.
        return subprocess.Popen(
            [str(self.ctx.args.magpie.resolve()), "contribute", "contribute.txt"],
            cwd=self.dir, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True,
        )

    def finish(self, process: subprocess.Popen, timeout: Optional[float] = None) -> str:
        try:
            output, _ = process.communicate(timeout=timeout or self.ctx.remaining())
        except subprocess.TimeoutExpired:
            process.kill()
            output, _ = process.communicate()
            raise Failure(f"magpie contribute in {self.dir.name} did not finish:\n"
                          f"{output[-3000:]}")
        expect(process.returncode == 0,
               f"magpie contribute exited {process.returncode}:\n{output[-3000:]}")
        return output

    def run(self, tasks: int, server: Optional[str] = None, succeed: bool = True) -> str:
        started = time.time()
        output = self.finish(self.start(tasks, server))
        log(f"magpie ({self.dir.name}) exited after {time.time() - started:.0f}s")
        if succeed:
            for sign in FAILURE_SIGNS:
                expect(sign not in output, f"a task failed ({sign!r}):\n{output[-3000:]}")
            if "started task #" in output:
                expect(FINISHED_LINE.search(output) is not None,
                       f"no finished line says how long its task took:\n{output[-3000:]}")
        return output

    def remove(self) -> None:
        shutil.rmtree(self.dir, ignore_errors=True)


def contribute(ctx: Context, tasks: int) -> str:
    """Runs `magpie contribute` against the checkout's own data directory
    until it completes `tasks` tasks. M-1 to M-4 run this way, so M-4 can
    assert that leave generation writes nothing into that directory."""
    worker = Worker(ctx, "shared", shared_data=True)
    try:
        return worker.run(tasks)
    finally:
        worker.remove()


def run_job(ctx: Context, data: dict, body: dict, check, needs_build: bool = False) -> None:
    deactivate_everything(ctx)
    job_id = create_and_activate(ctx, data, body)
    try:
        if needs_build:
            build_derived(ctx)
        output = contribute(ctx, ctx.args.tasks)
        claims = completed_claims(ctx, job_id)
        expect(claims >= ctx.args.tasks,
               f"{body['job_type']}: {claims} accepted claims, "
               f"expected at least {ctx.args.tasks}:\n{output[-3000:]}")
        check(job_id)
        log(f"{body['job_type']}: ok ({claims} accepted claims)")
    finally:
        delete_job(ctx, job_id)


# --- players ----------------------------------------------------------------


def static_players(ctx: Context) -> dict:
    data = ctx.data
    return {
        # No wordmap: these jobs are dispatched at once, without the builder.
        "player1_config_id": create_player(ctx, data, "e2e-static-equity",
                                           {"use_wordmap": False, "use_rit": False}),
        "player2_config_id": create_player(ctx, data, "e2e-static-score",
                                           {"sort_strategy": "score", "use_wordmap": False,
                                            "use_rit": False}),
    }


def wordmap_players(ctx: Context) -> dict:
    data = ctx.data
    return {
        # A wordmap and no table: M-10 is the retired rack info table's case.
        "player1_config_id": create_player(ctx, data, "e2e-wordmap-equity",
                                           {"use_wordmap": True, "use_rit": False}),
        "player2_config_id": create_player(ctx, data, "e2e-wordmap-score",
                                           {"sort_strategy": "score", "use_wordmap": True,
                                            "use_rit": False}),
    }


def leave_player(ctx: Context, data: dict, name: str) -> str:
    # What job creation holds a leave job's player to: static, sorting on
    # equity, no rack info table. With a wordmap, so the job pins one.
    return create_player(ctx, data, name, {"use_wordmap": True, "use_rit": False})


def simming_player(ctx: Context) -> str:
    # `all`, not `best`: -r best is MOVE_RECORD_BEST, which leaves movegen with
    # one play, so a simmer configured that way has nothing to choose between
    # and every rack comes back with a single move. Job creation refuses the
    # combination now; this is the config that actually ranks.
    return create_player(ctx, ctx.data, "e2e-simming", {
        "recorder_type": "all",
        "winpct_id": ctx.winpct, "num_plies": 2, "num_plays": 5, "num_plies_recorded": 2,
        "max_iterations": 60, "stopping_pct": 99, "time_limit_secs": 0, "use_wordmap": False,
        "use_rit": False,
    })


def static_best_player(ctx: Context) -> str:
    # One move per rack, which `best` is exactly right for -- and is what
    # `num_plays_recorded` 1 says. It also asks for a wordmap, so its job goes
    # through the derived-file path: the server builds and hashes one, and
    # MAGPIE builds its own and compares.
    return create_player(ctx, ctx.data, "e2e-static-best",
                         {"num_plays_recorded": 1, "use_wordmap": True, "use_rit": False})


def solving_player(ctx: Context) -> str:
    # A static player that solves its endgames and a small pre-endgame: two
    # plies of endgame, PEG at a bag of one or two, a two-play schedule and no
    # nested lookahead. Small on purpose: a pre-endgame solve has no time
    # limit, and at a bag of four even this schedule took a minute a game on
    # two threads, where at two a game takes about a second.
    return create_player(ctx, ctx.data, "e2e-solving", {
        "use_wordmap": False, "use_rit": False,
        "endgame_plies": 2, "peg_max_bag": 2, "peg_stage_top_k": [2], "peg_nested": False,
    })


def play_chooser_players(ctx: Context) -> dict:
    """What MAGPIE 0.3.0 added, on small budgets: a PlayChooser player with
    every data table and its lexicon's book, against a simmer that infers with
    temperatures and steers its inferences."""
    tables = data_tables(ctx)
    return {
        "player1_config_id": create_player(ctx, ctx.data, "e2e-play-chooser", {
            "play_chooser": {"book": published_book(ctx)}, "num_plies": 0,
            "movegens_per_move": 3_000, "winpct_id": ctx.winpct, "num_plies_recorded": 2,
            "use_wordmap": False, "use_rit": False, **tables,
        }),
        "player2_config_id": create_player(ctx, ctx.data, "e2e-steered", {
            "recorder_type": "all", "winpct_id": ctx.winpct, "num_plies": 2, "num_plays": 5,
            "num_plies_recorded": 2, "max_iterations": 50, "stopping_pct": 99,
            "time_limit_secs": 0, "use_inference": True, "movegens_per_move": 5_000,
            "inference_steer": {"enabled": True, "racks": 8, "rollouts": 2, "max_bag": 1000},
            "use_wordmap": False, "use_rit": False, **tables,
        }),
    }


def data_tables(ctx: Context) -> dict:
    """The three tables of the lexicon the run plays with, as a create request
    names them."""
    rows = ctx.get("/api/admin/input-data", "list input data")
    kwg = next(row for row in rows if row["id"] == ctx.data["kwg"])
    ids = {}
    for role, suffix in (("pat", ""), ("inftemp", "_inftemp"), ("pegadjust", "_pegadjust")):
        found = [row["id"] for row in rows
                 if row["role"] == role and row["name"] == kwg["name"] + suffix
                 and row["tarball_date"] == kwg["tarball_date"]]
        expect(len(found) == 1, f"{len(found)} {role} tables imported for {kwg['name']}")
        ids[f"{role}_id"] = found[0]
    return ids


def published_book(ctx: Context) -> Optional[str]:
    """The book birdtest offers for the lexicon, if any (`opening_book.rs`)."""
    name = ctx.psql(f"SELECT name FROM input_data WHERE id = '{ctx.data['kwg']}'")
    return name if name == "CSW24" else None


def seats(players: dict) -> dict:
    """A games or pairs body's players, from a player 1 / player 2 pair: the
    two configs, or one named once for a self-play job (the same config
    twice in the list is refused)."""
    p1, p2 = players["player1_config_id"], players["player2_config_id"]
    return {"player_config_ids": [p1] if p1 == p2 else [p1, p2]}


def games_body(players: dict, batch: int, **extra) -> dict:
    return {"job_type": "games", **seats(players), "games_per_batch": batch, "test_enabled": True,
            "min_games": 1_000_000, "max_games": 1_000_000, **extra}


# --- the small data ---------------------------------------------------------


def small_data(ctx: Context) -> dict:
    """Imports the two-letter data and returns its ids, or fails naming the
    setting that points the backend at the stand-in."""
    expect(ctx.args.github_fixture_port is not None,
           "this case needs --github-fixture-port, with the backend's GITHUB_API_URL and "
           "GITHUB_RAW_URL pointing at http://<this host>:<port>/api and /raw "
           "(scripts/e2e_magpie_native.sh sets both)")
    import_args = argparse.Namespace(tarball_date=SMALL_DATE, git_ref=SMALL_REF,
                                     import_timeout=min(300, ctx.remaining()))
    try:
        seed.import_input_data(ctx.client, import_args)
    except seed.SeedError as err:
        raise Failure(f"importing the small data failed ({err}). Is the backend's "
                      "GITHUB_API_URL/GITHUB_RAW_URL pointing at this script's "
                      f"--github-fixture-port {ctx.args.github_fixture_port}?")
    rows = ctx.get("/api/admin/input-data", "list input data")

    def find(role: str, name: str) -> str:
        for row in rows:
            if row["role"] == role and row["name"] == name:
                return row["id"]
        raise Failure(f"the small data has no {role} {name}")

    return {"kwg": find("kwg", "CSW21_ab"), "klv": find("klv", "CSW21_ab"),
            "letterdist": find("letterdist", "english_ab"), "layout": ctx.data["layout"]}


def remove_small_data(ctx: Context) -> None:
    """Everything that pins the two-letter data, and then the data: a rerun
    starts from an import, not from a leftover."""
    ids = ctx.psql(f"SELECT id FROM input_data WHERE tarball_date = '{SMALL_DATE}'")
    ids = ids.split("\n") if ids else []
    if not ids:
        return
    quoted = ",".join(f"'{i}'" for i in ids)
    jobs = ctx.psql(f"SELECT id FROM jobs WHERE letterdist_id IN ({quoted})")
    for job_id in (jobs.split("\n") if jobs else []):
        delete_job(ctx, job_id)
    players = ctx.psql(f"SELECT id FROM player_configs WHERE kwg_id IN ({quoted})")
    for player_id in (players.split("\n") if players else []):
        ctx.delete(f"/api/admin/player-configs/{player_id}", "delete player config")
    # Reference copies the builder recorded; no endpoint removes one.
    ctx.psql(f"DELETE FROM derived_data WHERE kwg_id IN ({quoted}) "
             f"OR klv_id IN ({quoted}) OR letterdist_id IN ({quoted})")
    for input_id in ids:
        ctx.delete(f"/api/admin/input-data/{input_id}", "delete input data")


# --- M-1 to M-4 --------------------------------------------------------------


def case_games(ctx: Context) -> None:
    """M-1"""
    def games_counted(job_id: str) -> None:
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        expect(stats["games"]["units_completed"] > 0, f"no games counted: {stats['games']}")

    run_job(ctx, ctx.data, games_body(static_players(ctx), 2), games_counted)


def case_pairs(ctx: Context) -> None:
    """M-2"""
    def pairs_counted(job_id: str) -> None:
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        penta = stats["games"]["pentanomial"]
        expect(sum(penta) > 0, f"no pairs counted: {stats['games']}")
        # Also enforced by the server on every accepted result; asserted here
        # on the aggregate so the invariant is visible in this tier too.
        expect(sum(penta) == stats["games"]["units_completed"],
               f"pentanomial {penta} does not count every pair: {stats['games']}")

    run_job(ctx, ctx.data, {"job_type": "game_pairs", **seats(static_players(ctx)),
                            "pairs_per_batch": 2, "test_enabled": True,
                            "min_pairs": 1000, "max_pairs": 1000},
            pairs_counted)


def case_opening_racks(ctx: Context) -> None:
    """M-3, for a static and a simming player."""
    def best_moves(job_id: str) -> None:
        page = ctx.get(f"/api/jobs/{job_id}/results", "results")
        expect(page["items"] and all(r["best_move"] for r in page["items"]),
               f"racks without a best move: {page['items'][:3]}")

    def simulated_statistics(job_id: str) -> None:
        page = ctx.get(f"/api/jobs/{job_id}/results", "results")
        expect(page["items"] and all(r["best_move"] for r in page["items"]),
               f"racks without a best move: {page['items'][:3]}")
        # A simmer ranks far more than it reports, and num_moves is the only
        # record of how many. One would mean the recorder kept the best play
        # alone and the simulation had nothing to do.
        expect(ranked_moves(page["items"]) > 1,
               f"the simmer ranked one move per rack: {page['items'][:3]}")
        row = ctx.psql(
            "SELECT COUNT(*) FILTER (WHERE m.win_percentage IS NOT NULL), "
            "       COUNT(*) FILTER (WHERE m.blended_utility IS NOT NULL), "
            "       (SELECT COUNT(*) FROM position_analysis_plies p "
            "        JOIN position_analysis_moves pm ON pm.id = p.move_id "
            "        JOIN position_analysis_records pr ON pr.id = pm.record_id "
            f"       WHERE pr.job_id = '{job_id}') "
            "FROM position_analysis_moves m "
            "JOIN position_analysis_records r ON r.id = m.record_id "
            f"WHERE r.job_id = '{job_id}'")
        win, utility, plies = (int(v) for v in row.split("|"))
        expect(win > 0 and utility > 0 and plies > 0,
               f"simulated statistics missing: win%={win} utility={utility} plies={plies}")

    run_job(ctx, ctx.data, {"job_type": "opening_rack", "player_config_id": static_best_player(ctx),
                            "racks_per_batch": 20, "rack_size": 7}, best_moves,
            needs_build=True)
    run_job(ctx, ctx.data, {"job_type": "opening_rack", "player_config_id": simming_player(ctx),
                            "racks_per_batch": 3, "rack_size": 7}, simulated_statistics)

    # A job may choose racks smaller than a full rack (1 to 7 tiles). The
    # request does not restate the size, so a worker that required full racks
    # refused every task of such a job (MAGPIE 0a69b625, fixed after it).
    def three_tile_racks(job_id: str) -> None:
        page = ctx.get(f"/api/jobs/{job_id}/results", "results")
        expect(page["items"] and all(len(r["rack"]) == 3 for r in page["items"]),
               f"expected analysed 3-tile racks: {page['items'][:3]}")

    run_job(ctx, ctx.data, {"job_type": "opening_rack", "player_config_id": static_best_player(ctx),
                            "racks_per_batch": 20, "rack_size": 3}, three_tile_racks)


def case_leave(ctx: Context) -> None:
    """M-4"""
    lexica = ctx.args.magpie_root / "data" / "lexica"
    before = {p.name for p in lexica.iterdir()}

    def leave_occurrences(job_id: str) -> None:
        # An accepted leave result is staged, and folded into the per-rack
        # totals by a merge -- half-hourly, or when a generation nears its end.
        # Both halves are asserted: the submissions staged something and moved
        # the generation's live counters, and a merge folds it in.
        staged = int(ctx.psql(
            f"SELECT COUNT(*) FROM leave_rack_staging WHERE job_id = '{job_id}'"))
        merged_already = int(ctx.psql(
            "SELECT COUNT(*) FROM leave_rack_progress "
            f"WHERE job_id = '{job_id}' AND generation = 1 AND occurrence_count > 0"))
        expect(staged > 0 or merged_already > 0, "no leave result was staged or merged")
        played = int(ctx.psql(
            "SELECT COALESCE(SUM(games_played), 0) FROM leave_generation_progress "
            f"WHERE job_id = '{job_id}'"))
        expect(played > 0, "the generation's live counters did not move")
        # Every rack a real MAGPIE reported names a row of the universe. MAGPIE
        # spells a rack blanks last (`AEINST?`), the universe blanks first, and
        # until the thirty-second audit every blank rack was dropped silently.
        distinct = int(ctx.psql(
            "SELECT COUNT(DISTINCT r) FROM leave_rack_staging s, unnest(s.racks) r "
            f"WHERE s.job_id = '{job_id}'"))
        outcome = ctx.post(f"/api/admin/jobs/{job_id}/merge-progress", "merge leave progress")
        expect(outcome["folds_merged"] == staged,
               f"merged {outcome['folds_merged']} staged results, expected {staged}")
        expect(outcome["racks_updated"] == distinct,
               f"{distinct - outcome['racks_updated']} of {distinct} reported racks "
               "matched no rack of the universe")
        blanks = int(ctx.psql(
            "SELECT COUNT(*) FROM leave_rack_progress "
            f"WHERE job_id = '{job_id}' AND generation = 1 AND occurrence_count > 0 "
            "AND rack LIKE '?%'"))
        expect(blanks > 0, "no rack holding a blank was counted")
        left = int(ctx.psql(
            f"SELECT COUNT(*) FROM leave_rack_staging WHERE job_id = '{job_id}'"))
        expect(left == 0, f"{left} results still staged after a merge")
        occurred = int(ctx.psql(
            "SELECT COUNT(*) FROM leave_rack_progress "
            f"WHERE job_id = '{job_id}' AND generation = 1 AND occurrence_count > 0"))
        expect(occurred > 0, "no rack occurrences folded into generation 1")
        short = int(ctx.psql(
            f"SELECT COUNT(*) FROM leave_rack_progress WHERE job_id = '{job_id}' "
            "AND length(rack) <> 7"))
        expect(short == 0, f"{short} progress rows are not full racks")
        written = sorted({p.name for p in lexica.iterdir()} - before)
        stray = [name for name in written if "_gen_" in name or name.endswith("_report.txt")]
        expect(not stray, f"leave generation wrote into MAGPIE's data directory: {stray}")

    # With the wordmap the job's player asks for: the builder finds the
    # wordmap already built if M-3 ran, and the worker its own copy matching.
    run_job(ctx, ctx.data, {"job_type": "leave_generation",
                            "player_config_id": leave_player(ctx, ctx.data, "e2e-leave"),
                            "num_iterations": 20, "target_rack_counts": [1],
                            "racks_per_task": 50},
            leave_occurrences, needs_build=True)


# --- M-5 to M-11 -------------------------------------------------------------


# The first MAGPIE that fetches a pinned file it does not have.
FETCH_MIN_MAGPIE = "0.2.0"


def fetches_inputs(ctx: Context) -> bool:
    return seed.version_key(magpie_version(ctx)) >= seed.version_key(FETCH_MIN_MAGPIE)


# The first that plays PlayChooser players, steered inferences and data tables.
PLAY_CHOOSER_MIN_MAGPIE = "0.3.0"


def plays_play_chooser(ctx: Context) -> bool:
    return seed.version_key(magpie_version(ctx)) >= seed.version_key(PLAY_CHOOSER_MIN_MAGPIE)


def case_missing_data(ctx: Context) -> None:
    """M-5: a worker whose copy of a file differs from the one the job pins,
    and that cannot get the pinned one from the server, declines with
    `missing_data` rather than contributing.

    A MAGPIE that fetches (0.2.0) is given a file the server does not hold:
    the job's leaves, with the object taken off their row for the length of
    the case -- what a win% model imported before the server stored them
    looks like. An older one cannot fetch anything, so any file will do, and
    it keeps the letter distribution it has always been tested with."""
    deactivate_everything(ctx)
    fetching = fetches_inputs(ctx)
    row = ctx.data["klv"] if fetching else ctx.data["letterdist"]
    role, name, inside = ctx.psql(
        f"SELECT role || ' ' || name || ' ' || path FROM input_data WHERE id = '{row}'").split()
    if fetching:
        ctx.psql(f"UPDATE input_data SET object_key = NULL WHERE id = '{row}'")
    # Created after the row lost its object: a job's expected files, with
    # where each can be fetched, are read once per job.
    job_id = create_and_activate(ctx, ctx.data, games_body(static_players(ctx), 2))
    worker = Worker(ctx, "m5", altered={inside: b"\n"})
    try:
        output = worker.run(tasks=1, succeed=False)
        actual = sha256_file(worker.data / inside)
        expected = ctx.psql(f"SELECT sha256 FROM input_data WHERE id = '{row}'")
        expect(actual != expected, f"the altered {inside} still matches")

        expect(claim_states(ctx, job_id) == ["declined"],
               f"expected one declined claim, found {claim_states(ctx, job_id)}:\n{output[-2000:]}")
        expect(decline_reasons(ctx, job_id) == ["missing_data"],
               f"decline reasons: {decline_reasons(ctx, job_id)}")
        gaps = data_gaps(ctx, job_id)
        expect(gaps == [[role, name, expected, actual]],
               f"worker_data_gaps: {gaps}, expected {name} with {expected} / {actual}")
        expect(stored_results(ctx, job_id) == 0, "a result was stored for a declined task")
        expect(not (worker.data / "birdtest").exists(),
               "a worker that fetched nothing made a directory for fetched files")
        # The job is now in the worker's unsupported set, and it is the only
        # one active: the server's answer is a data shutdown, and MAGPIE stops.
        expect("Cannot contribute to any available job" in output
               and "download_data.sh" in output,
               f"MAGPIE did not report the data shutdown:\n{output[-2000:]}")
        log(f"M-5: declined with missing_data; the gap names {inside} with both digests")
    finally:
        delete_job(ctx, job_id)
        worker.remove()
        if fetching:
            ctx.psql("UPDATE input_data SET object_key = 'inputs/' || sha256 "
                     f"WHERE id = '{row}'")


def case_fetched_inputs(ctx: Context) -> None:
    """M-20: a worker whose letter distribution and leaves are not the ones
    the job pins fetches both from the server and plays, leaving its own files
    as they were."""
    if not fetches_inputs(ctx):
        log(f"M-20: skipped: MAGPIE {magpie_version(ctx)} is older than {FETCH_MIN_MAGPIE}, "
            "the first that fetches a pinned file")
        return
    deactivate_everything(ctx)
    pinned = {}
    for row in (ctx.data["letterdist"], ctx.data["klv"]):
        inside, digest = ctx.psql(
            f"SELECT path || ' ' || sha256 FROM input_data WHERE id = '{row}'").split()
        pinned[inside] = digest
    job_id = create_and_activate(ctx, ctx.data, games_body(static_players(ctx), 2))
    # One from the row (the distribution) and one from the object store (the
    # leaves): the two places the server keeps a file's bytes.
    worker = Worker(ctx, "m20", altered={inside: b"\n" for inside in pinned})
    own = {inside: sha256_file(worker.data / inside) for inside in pinned}
    try:
        output = worker.run(ctx.args.tasks)
        claims = completed_claims(ctx, job_id)
        expect(claims >= ctx.args.tasks,
               f"{claims} accepted claims, expected at least {ctx.args.tasks}:\n{output[-3000:]}")
        expect(decline_reasons(ctx, job_id) == [],
               f"declined: {decline_reasons(ctx, job_id)}:\n{output[-3000:]}")
        expect(data_gaps(ctx, job_id) == [], f"worker_data_gaps: {data_gaps(ctx, job_id)}")
        directories = list((worker.data / "birdtest").iterdir())
        expect(len(directories) == 1,
               f"one directory of fetched files, found {[d.name for d in directories]}")
        for inside, digest in pinned.items():
            expect(f"fetched {inside} from the server" in output,
                   f"no line says {inside} was fetched:\n{output[-3000:]}")
            expect(sha256_file(directories[0] / inside) == digest,
                   f"the fetched {inside} is not the pinned file")
            expect(sha256_file(worker.data / inside) == own[inside],
                   f"the worker's own {inside} was written over")
        fetched = {str(path.relative_to(directories[0]))
                   for path in directories[0].rglob("*") if path.is_file()}
        expect(fetched == set(pinned),
               f"fetched {sorted(fetched)}, expected only {sorted(pinned)}")

        # What it fetched is kept: the next run asks the server for nothing.
        again = worker.run(1)
        expect("fetched " not in again, f"a kept file was fetched again:\n{again[-3000:]}")
        expect(completed_claims(ctx, job_id) > claims, "the second run completed no task")
        log(f"M-20: fetched {', '.join(sorted(pinned))} and completed "
            f"{completed_claims(ctx, job_id)} tasks; its own files are untouched")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_version_floor(ctx: Context) -> None:
    """M-6"""
    deactivate_everything(ctx)
    players = static_players(ctx)

    # The real server: a job above this build's version is never handed out.
    # With nothing else active, the answer is a shutdown naming the floor.
    major, minor, _ = seed.version_key(magpie_version(ctx))
    above = f"{major}.{minor + 1}.0"
    job_id = create_and_activate(ctx, ctx.data,
                                 games_body(players, 2, min_magpie_version=above))
    worker = Worker(ctx, "m6")
    try:
        output = worker.run(tasks=1, succeed=False)
        expect(f"Update MAGPIE to {above} or newer" in output,
               f"MAGPIE was not told to update:\n{output[-2000:]}")
        expect(claim_states(ctx, job_id) == [], "a job above the worker's version was claimed")
    finally:
        delete_job(ctx, job_id)

    # A server that does not filter -- an older one, or a floor raised after
    # dispatch: MAGPIE's own cross-check declines the job with
    # `magpie_version`. Stood in for by a proxy raising the floor on every
    # assignment it passes back.
    def raise_floor(path: str, body: dict) -> dict:
        if path.startswith("/api/worker/task") and "task_request" in body:
            return {**body, "min_magpie_version": "99.0.0"}
        return body

    job_id = create_and_activate(ctx, ctx.data, games_body(players, 2))
    proxy = capture_contract.RecordingProxy(
        ("127.0.0.1", 0), ctx.args.api, capture_contract.Recorder(None, ()), raise_floor
    ).start()
    try:
        output = worker.run(tasks=1, server=proxy.url, succeed=False)
        expect("declining a job that requires MAGPIE 99.0.0" in output,
               f"MAGPIE did not decline the job:\n{output[-2000:]}")
        expect(claim_states(ctx, job_id) == ["declined"],
               f"claims: {claim_states(ctx, job_id)}")
        expect(decline_reasons(ctx, job_id) == ["magpie_version"],
               f"decline reasons: {decline_reasons(ctx, job_id)}")
        expect(data_gaps(ctx, job_id) == [], "a version decline recorded data gaps")
        expect(stored_results(ctx, job_id) == 0, "a result was stored for a declined task")
        log("M-6: floor above the build -> magpie_too_old shutdown; "
            "an assignment above it anyway -> declined with magpie_version")
    finally:
        proxy.stop()
        delete_job(ctx, job_id)
        worker.remove()


def case_positions(ctx: Context) -> None:
    """M-7: every position `capture_positions` stores is a CGP MAGPIE loads."""
    deactivate_everything(ctx)
    job_id = create_and_activate(ctx, ctx.data,
                                 games_body(static_players(ctx), 2, capture_positions=True))
    worker = Worker(ctx, "m7")
    try:
        worker.run(tasks=1)
        rows = ctx.psql("SELECT position FROM position_analysis_records "
                        f"WHERE job_id = '{job_id}' AND position IS NOT NULL "
                        "ORDER BY game_index, turn_number")
        positions = rows.split("\n") if rows else []
        expect(len(positions) >= 10, f"only {len(positions)} positions captured in a game")
        # Each position in a MAGPIE of its own: an interactive session reads
        # the next line while a command runs and takes it for an async one.
        # `cgp` takes the four CGP fields; the lexicon and distribution the
        # job pins follow. MAGPIE exits 0 either way, so what decides is
        # whether it printed an error -- and a corrupted position is fed first
        # to show that it does.
        def load(cgp: str) -> str:
            run = subprocess.run(
                [str(ctx.args.magpie.resolve()),
                 f"cgp {cgp} -lex NWL23 -ld english -wmp false"],
                cwd=worker.dir, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                timeout=min(60, ctx.remaining()),
            )
            return run.stdout + run.stderr

        board, rest = positions[-1].split(" ", 1)
        corrupted = load(f"{board.split('/', 1)[1]} {rest}")
        expect("(error" in corrupted,
               f"a position missing a row loaded without complaint: {corrupted!r}")
        for cgp in positions:
            output = load(cgp)
            expect("(error" not in output and "error" not in output.lower(),
                   f"MAGPIE refused a captured position:\n{cgp}\n{output}")
        log(f"M-7: {len(positions)} captured positions all load in MAGPIE")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_inference(ctx: Context) -> None:
    """M-16: a simmer that infers reports what it inferred on each position it
    captures past a game's first turn, and the server keeps it beside the
    position: a leave count, draws, a mean equity and at most ten leaves, most
    drawn first -- and none on a first turn."""
    deactivate_everything(ctx)
    inferring = {
        "recorder_type": "all", "winpct_id": ctx.winpct, "num_plies": 2, "num_plays": 5,
        "num_plies_recorded": 2, "num_plays_recorded": 5, "max_iterations": 20,
        "stopping_pct": 99, "time_limit_secs": 0, "use_inference": True,
        "use_wordmap": False, "use_rit": False,
    }
    players = {
        "player1_config_id": create_player(ctx, ctx.data, "e2e-inferring-1", inferring),
        "player2_config_id": create_player(ctx, ctx.data, "e2e-inferring-2", inferring),
    }
    job_id = create_and_activate(ctx, ctx.data, games_body(players, 2, capture_positions=True))
    worker = Worker(ctx, "m16")
    try:
        worker.run(tasks=1)
        rows = ctx.psql(
            "SELECT r.turn_number, i.num_leaves, i.total_draws, "
            "       jsonb_array_length(i.leaves), "
            "       (SELECT COUNT(*) FROM jsonb_array_elements(i.leaves) WITH ORDINALITY a(l, n) "
            "        JOIN jsonb_array_elements(i.leaves) WITH ORDINALITY b(l, n) ON b.n = a.n + 1 "
            "        WHERE (b.l->>'draws')::bigint > (a.l->>'draws')::bigint) "
            "FROM position_analysis_records r "
            "JOIN position_analysis_inference i ON i.record_id = r.id "
            f"WHERE r.job_id = '{job_id}'")
        inferred = [line.split("|") for line in rows.split("\n")] if rows else []
        expect(inferred, "no captured position kept an inference")
        # An inference can find no leave at all: at the default margin of 0, a
        # simmer's move is often one no rack makes the static best. It is
        # kept, saying so, with nothing listed.
        with_leaves = 0
        for turn, found, draws, listed, out_of_order in inferred:
            expect(int(turn) > 0, f"an inference on turn {turn}")
            expect(int(listed) <= 10 and int(found) >= int(listed)
                   and (int(listed) > 0) == (int(found) > 0),
                   f"{listed} leaves listed of {found} found")
            expect((int(draws) > 0) == (int(found) > 0) and int(out_of_order) == 0,
                   f"draws {draws} for {found} leaves, {out_of_order} leaves out of order")
            with_leaves += int(found) > 0
        positions = int(ctx.psql(f"SELECT COUNT(*) FROM position_analysis_records "
                                 f"WHERE job_id = '{job_id}' AND turn_number > 0"))
        log(f"M-16: {len(inferred)} of {positions} positions past a first turn kept an "
            f"inference, {with_leaves} of them with leaves")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_movegen_budget(ctx: Context) -> None:
    """M-18: a player's movegen budget per move reaches MAGPIE and binds. The
    same simmer plays two games against a static player twice: without a
    budget, its iteration budget runs a few thousand generations a move;
    with 2,000 a move, the job's reported movegens per game fall well below."""
    deactivate_everything(ctx)
    simmer = {
        "recorder_type": "all", "winpct_id": ctx.winpct, "num_plies": 2, "num_plays": 10,
        "num_plies_recorded": 2, "num_plays_recorded": 5, "max_iterations": 5000,
        "stopping_pct": 99, "time_limit_secs": 0, "use_inference": False,
        "use_wordmap": False, "use_rit": False,
    }
    opponent = create_player(ctx, ctx.data, "e2e-budget-opponent", {"use_wordmap": False, "use_rit": False})
    per_game = {}
    for label, budget in (("unbudgeted", None), ("budgeted", 2_000)):
        body = {**simmer, "movegens_per_move": budget}
        players = {
            "player1_config_id": create_player(ctx, ctx.data, f"e2e-budget-{label}", body),
            "player2_config_id": opponent,
        }
        job_id = create_and_activate(ctx, ctx.data, games_body(players, 2))
        worker = Worker(ctx, f"m18-{label}")
        try:
            worker.run(tasks=1)
            movegens, games = ctx.psql(
                "SELECT COALESCE(SUM(c.movegens), 0), "
                "       (SELECT COALESCE(SUM(games), 0) FROM game_results "
                f"        WHERE job_id = '{job_id}') "
                f"FROM task_claims c WHERE c.job_id = '{job_id}' AND c.state = 'completed'"
            ).split("|")
            expect(int(games) > 0, f"the {label} job played no games")
            per_game[label] = int(movegens) / int(games)
        finally:
            delete_job(ctx, job_id)
            worker.remove()
    log(f"M-18: {per_game['unbudgeted']:,.0f} movegens a game without a budget, "
        f"{per_game['budgeted']:,.0f} with 2,000 a move")
    expect(per_game["budgeted"] < per_game["unbudgeted"] / 2,
           f"a budget of 2,000 a move did not cut the movegens a game: {per_game}")


def case_first_divergences(ctx: Context) -> None:
    """M-14: a game-pairs job keeping first divergences stores, from each pair
    that diverged, both games' positions at one turn of one position, each
    player's own answer first; from a pair played identically, nothing."""
    deactivate_everything(ctx)
    # Equity against score, which disagree within a few turns, in pairs: four
    # tasks of five pairs.
    job_id = create_and_activate(ctx, ctx.data, {
        "job_type": "game_pairs", **seats(static_players(ctx)), "pairs_per_batch": 5,
        "test_enabled": True, "min_pairs": 1_000_000, "max_pairs": 1_000_000,
        "capture_positions": True, "capture_first_divergence": True})
    worker = Worker(ctx, "m14")
    try:
        worker.run(tasks=4)
        divergent_pairs = int(ctx.psql(
            "SELECT COALESCE(SUM(divergent_games), 0) / 2 FROM game_results "
            f"WHERE job_id = '{job_id}'"))
        rows = ctx.psql(
            "SELECT r.task_id, r.game_index, r.turn_number, r.rack, "
            "split_part(r.position, ' ', 1), m.move "
            "FROM position_analysis_records r JOIN position_analysis_moves m "
            "ON m.record_id = r.id AND m.rank = 1 "
            f"WHERE r.job_id = '{job_id}' ORDER BY r.task_id, r.game_index")
        pairs: Dict[tuple, list] = {}
        for row in (rows.split("\n") if rows else []):
            task, game, turn, rack, board, best = row.split("|")
            pairs.setdefault((task, int(game) // 2), []).append((int(game), turn, rack, board, best))
        expect(divergent_pairs > 0, "no pair diverged; equity and score should disagree")
        expect(len(pairs) == divergent_pairs,
               f"{len(pairs)} pairs kept positions, {divergent_pairs} diverged")
        for (task, pair), kept in pairs.items():
            expect(len(kept) == 2, f"pair {pair} of task {task} kept {len(kept)} positions: {kept}")
            (g1, t1, r1, b1, m1), (g2, t2, r2, b2, m2) = kept
            expect((g1, g2) == (2 * pair, 2 * pair + 1), f"pair {pair}'s games are {g1} and {g2}")
            expect(t1 == t2 and r1 == r2 and b1 == b2,
                   f"pair {pair} of task {task}: not one turn of one position: {kept}")
            expect(m1 != m2, f"pair {pair} of task {task} diverged on one best move, {m1}")
        log(f"M-14: {divergent_pairs} divergent pairs, each kept as one position "
            "with each player's answer")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_solvers(ctx: Context) -> None:
    """M-12: a player that solves plays its pre-endgame and endgame turns with
    the solvers, and the positions it captures there say so."""
    deactivate_everything(ctx)
    # Both seats solve, and four games, so a pre-endgame turn (a bag of one or
    # two on a solving player's turn) is all but certain to come up.
    solver = solving_player(ctx)
    players = {"player1_config_id": solver, "player2_config_id": solver}
    job_id = create_and_activate(ctx, ctx.data, games_body(players, 4, capture_positions=True))
    worker = Worker(ctx, "m12")
    try:
        worker.run(tasks=1)
        expect(completed_claims(ctx, job_id) == 1, "the solving task did not complete")
        rows = ctx.psql(
            "SELECT r.analysis, count(*) FILTER (WHERE m.mean_spread IS NOT NULL "
            "AND m.fidelity_plies IS NOT NULL), count(*) "
            "FROM position_analysis_records r JOIN position_analysis_moves m "
            f"ON m.record_id = r.id WHERE r.job_id = '{job_id}' GROUP BY r.analysis")
        counts = {line.split("|")[0]: (int(line.split("|")[1]), int(line.split("|")[2]))
                  for line in rows.split("\n") if line}
        expect("endgame" in counts, f"no endgame position was captured: {counts}")
        expect("peg" in counts, f"no pre-endgame position was captured: {counts}")
        expect("static" in counts, f"no static position was captured: {counts}")
        for analysis in ("endgame", "peg"):
            solved, total = counts[analysis]
            expect(solved == total,
                   f"{total - solved} {analysis} moves lack a spread or a depth: {counts}")
        expect(counts["static"][0] == 0, f"a static position carries a solver's spread: {counts}")
        log(f"M-12: positions by analysis {counts}")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_solvers_many_threads(ctx: Context) -> None:
    """M-17: a solving job at 24 threads finishes, its solves sharing the
    threads with the games rather than each taking all of them."""
    deactivate_everything(ctx)
    solver = solving_player(ctx)
    players = {"player1_config_id": solver, "player2_config_id": solver}
    # A game per thread, so all 24 run at once and each reaches its solves.
    job_id = create_and_activate(ctx, ctx.data, games_body(players, 24))
    worker = Worker(ctx, "m17", threads=24)
    try:
        output = worker.run(tasks=1)
        expect(completed_claims(ctx, job_id) == 1,
               f"the 24-thread solving task did not complete:\n{output[-3000:]}")
        expect("finished task #1" in output, f"no finished line for the task:\n{output[-3000:]}")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_concurrent(ctx: Context) -> None:
    """M-9: two contributors at once, no duplicate seeds."""
    deactivate_everything(ctx)
    # Tasks long enough (a second or two each) that the two runs overlap for
    # certain, not by the luck of process start-up.
    batch, tasks = 500, 4
    job_id = create_and_activate(ctx, ctx.data, games_body(static_players(ctx), batch))
    workers = [Worker(ctx, "m9a"), Worker(ctx, "m9b")]
    try:
        processes = [w.start(tasks) for w in workers]
        outputs = [w.finish(p) for w, p in zip(workers, processes)]
        for output in outputs:
            for sign in FAILURE_SIGNS:
                expect(sign not in output, f"a task failed ({sign!r}):\n{output[-3000:]}")

        seeds = ctx.psql(f"SELECT seed FROM tasks WHERE job_id = '{job_id}' ORDER BY seed")
        seeds = [int(s) for s in seeds.split("\n")] if seeds else []
        expect(len(seeds) == len(set(seeds)), f"duplicate seeds: {seeds}")
        expect(len(seeds) == 2 * tasks and
               seeds == [seeds[0] + i * batch for i in range(len(seeds))],
               f"the seeds do not tile the space: {seeds}")
        per_task = ctx.psql(
            "SELECT COUNT(*) FROM task_claims c JOIN tasks t ON t.id = c.task_id "
            f"WHERE t.job_id = '{job_id}' AND c.state = 'completed' "
            "GROUP BY t.id HAVING COUNT(*) > 1")
        expect(per_task == "", "a task was completed twice")
        rows = ctx.psql(
            "SELECT c.claimed_by_anon_uuid, COUNT(*), "
            "       EXTRACT(EPOCH FROM MIN(c.claimed_at)), EXTRACT(EPOCH FROM MAX(c.claimed_at)) "
            "FROM task_claims c JOIN tasks t ON t.id = c.task_id "
            f"WHERE t.job_id = '{job_id}' AND c.state = 'completed' "
            "GROUP BY c.claimed_by_anon_uuid ORDER BY 1")
        identities = [r.split("|") for r in rows.split("\n")] if rows else []
        uuids = sorted(w.uuid() for w in workers)
        expect(sorted(i[0] for i in identities) == uuids and
               all(int(i[1]) == tasks for i in identities),
               f"expected {tasks} completed claims for each of {uuids}: {identities}")
        # Concurrent, not merely two runs: each worker claimed while the other
        # was between its first and last claim.
        (_, _, a_first, a_last), (_, _, b_first, b_last) = identities
        expect(max(float(a_first), float(b_first)) < min(float(a_last), float(b_last)),
               f"the two contributors did not overlap: {identities}")
        log(f"M-9: {len(seeds)} tasks, {len(set(seeds))} distinct seeds, two workers interleaved")
    finally:
        delete_job(ctx, job_id)
        for worker in workers:
            worker.remove()


def case_rack_info_table_retired(ctx: Context) -> None:
    """M-10"""
    deactivate_everything(ctx)
    remove_small_data(ctx)
    worker = None
    try:
        data = small_data(ctx)
        # Both players have `use_rit` stored, as configs from before the table
        # was retired do, and ask for a wordmap: the job needs that alone.
        players = {
            "player1_config_id": create_player(ctx, data, "e2e-ab-rit-equity",
                                               {"use_rit": True, "use_wordmap": True}),
            "player2_config_id": create_player(ctx, data, "e2e-ab-rit-score",
                                               {"sort_strategy": "score", "use_rit": True,
                                                "use_wordmap": True}),
        }
        stored = {c["name"]: c["use_rit"]
                  for c in ctx.get("/api/admin/player-configs", "list player configs")
                  if c["id"] in players.values()}
        expect(stored == {"e2e-ab-rit-equity": True, "e2e-ab-rit-score": True},
               f"use_rit as stored (as given): {stored}")
        job_id = create_and_activate(ctx, data, games_body(players, 2))
        roles = ctx.psql(f"SELECT string_agg(role, ',' ORDER BY role) FROM derived_data "
                         f"WHERE kwg_id = '{data['kwg']}'")
        expect(roles == "wmp", f"a use_rit job queued {roles!r}, not the wordmap alone")
        needed = ctx.get(f"/api/admin/jobs/{job_id}/derived-data", "the job's derived files")
        expect([f["role"] for f in needed] == ["wmp"], f"a use_rit job waits on {needed}")

        build_derived(ctx)
        worker = Worker(ctx, "m10", small=True)
        worker.run(tasks=2)
        built = [p.name for p in worker.data.rglob("*") if p.suffix == ".rit"]
        expect(built == [], f"the worker built a rack info table nobody asked for: {built}")
        expect(completed_claims(ctx, job_id) == 2, "the use_rit job completed no tasks")
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        expect(stats["games"]["units_completed"] == 4, f"games: {stats['games']}")
        log("M-10: a stored use_rit queues no table; the worker played 4 games with the "
            "wordmap alone")
    finally:
        remove_small_data(ctx)
        if worker:
            worker.remove()


def case_word_info_table_retired(ctx: Context) -> None:
    """M-13"""
    deactivate_everything(ctx)
    remove_small_data(ctx)
    worker = None
    try:
        data = small_data(ctx)
        # Player 1 has `use_wit` stored, as a config from before the table was
        # retired does, and neither asks for a wordmap (nor states `use_rit`,
        # retired too): the job needs nothing built.
        players = {
            "player1_config_id": create_player(ctx, data, "e2e-ab-wit-equity",
                                               {"use_wit": True, "use_wordmap": False,
                                                "use_rit": False}),
            "player2_config_id": create_player(ctx, data, "e2e-ab-wit-score",
                                               {"sort_strategy": "score", "use_wordmap": False,
                                                "use_rit": False}),
        }
        stored = {c["name"]: c["use_wit"]
                  for c in ctx.get("/api/admin/player-configs", "list player configs")
                  if c["id"] in players.values()}
        expect(stored == {"e2e-ab-wit-equity": True, "e2e-ab-wit-score": False},
               f"use_wit as stored (given, else false): {stored}")
        job_id = create_and_activate(ctx, data, games_body(players, 2))
        rows = ctx.psql(f"SELECT COUNT(*) FROM derived_data WHERE kwg_id = '{data['kwg']}'")
        expect(rows == "0", f"a use_wit job queued {rows} derived builds")
        needed = ctx.get(f"/api/admin/jobs/{job_id}/derived-data", "the job's derived files")
        expect(needed == [], f"a use_wit job waits on {needed}")

        # No build is run: the job is dispatched as it stands. (What the
        # claim says -- no `wit` file pinned, `use_wit` false for both players
        # -- is the backend's I-DERIVED-11.)
        worker = Worker(ctx, "m13", small=True)
        worker.run(tasks=2)
        built = [p.name for p in worker.data.rglob("*") if p.suffix in (".wit", ".wmp", ".rit")]
        expect(built == [], f"the worker built tables nobody asked for: {built}")
        expect(completed_claims(ctx, job_id) == 2, "the use_wit job completed no tasks")
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        expect(stats["games"]["units_completed"] == 4, f"games: {stats['games']}")
        log("M-13: a stored use_wit queues no build; the job was dispatched at once and the "
            "worker played 4 games without a word info table")
    finally:
        remove_small_data(ctx)
        if worker:
            worker.remove()


def case_derived_mismatch(ctx: Context) -> None:
    """M-11: the server's recorded wordmap hash is not what this build makes."""
    deactivate_everything(ctx)
    job_id = create_and_activate(ctx, ctx.data, {
        "job_type": "opening_rack", "player_config_id": static_best_player(ctx),
        "racks_per_batch": 5, "rack_size": 7})
    worker = Worker(ctx, "m11")
    where = "role = 'wmp' AND name = 'NWL23' AND state = 'built'"
    original = None
    try:
        build_derived(ctx)
        original = ctx.psql(f"SELECT sha256 FROM derived_data WHERE {where}")
        expect(len(original) == 64, f"no built NWL23 wordmap recorded: {original!r}")
        # What a server whose builder differs from this worker's would have
        # recorded: some other hash. Written before the job's first claim,
        # since the claim path remembers a job's hashes once it has read them.
        altered = original[:-1] + ("0" if original[-1] != "0" else "1")
        ctx.psql(f"UPDATE derived_data SET sha256 = '{altered}' WHERE {where}")

        output = worker.run(tasks=1, succeed=False)
        expect("declining this task: a file built here does not match" in output,
               f"MAGPIE did not decline over the wordmap:\n{output[-2000:]}")
        expect(claim_states(ctx, job_id) == ["declined"], f"claims: {claim_states(ctx, job_id)}")
        expect(decline_reasons(ctx, job_id) == ["derived_mismatch"],
               f"decline reasons: {decline_reasons(ctx, job_id)}")
        gaps = data_gaps(ctx, job_id)
        expect(gaps == [["wmp", "NWL23", altered, original]],
               f"worker_data_gaps: {gaps}, expected wmp NWL23 {altered} / {original}")
        # In its lexica, or beside a pinned file it fetched (an install whose
        # leaves are not the server's): wherever its builds go.
        built = list(worker.data.rglob("NWL23.wmp"))
        expect(len(built) == 1 and sha256_file(built[0]) == original,
               f"the worker's own wordmap is not the one the server built: {built}")
        expect(stored_results(ctx, job_id) == 0, "a result was stored for a declined task")
        log("M-11: declined with derived_mismatch; both digests reached worker_data_gaps")
    finally:
        if original:
            ctx.psql(f"UPDATE derived_data SET sha256 = '{original}' "
                     "WHERE role = 'wmp' AND name = 'NWL23'")
        delete_job(ctx, job_id)
        worker.remove()


# --- capturing the contract fixtures ----------------------------------------


def case_consensus(ctx: Context) -> None:
    """M-15"""
    # Reissues send candidates, which MAGPIE reads from 0.1.5. The nightly's
    # pinned leg builds the server image's MAGPIE, which may be older.
    version = magpie_version(ctx)
    if seed.version_key(version) < seed.version_key(seed.CANDIDATES_MIN_MAGPIE):
        log(f"M-15: skipped: MAGPIE {version} is older than {seed.CANDIDATES_MIN_MAGPIE}, "
            "the first to read a reissue's candidates")
        return
    deactivate_everything(ctx)
    remove_small_data(ctx)
    worker = None
    try:
        data = small_data(ctx)
        simmer = create_player(ctx, data, "e2e-ab-consensus", {
            "recorder_type": "all", "winpct_id": ctx.winpct, "num_plies": 1, "num_plays": 5,
            "num_plies_recorded": 1, "num_plays_recorded": 5, "max_iterations": 40,
            "stopping_pct": 99, "time_limit_secs": 0, "use_wordmap": False, "use_rit": False,
        })
        # Reanalysed over each rack's first-pass top three until one move
        # leads by two, three analyses at most: MAGPIE 0.1.5 reads the
        # candidates a reissue sends.
        job_id = create_and_activate(ctx, data, {
            "job_type": "opening_rack", "player_config_id": simmer, "racks_per_batch": 4,
            "rack_size": 7, "max_results_per_rack": 3, "win_margin": 2, "reissue_top_moves": 3,
            "min_magpie_version": "0.1.5",
        })
        # One task a run: how many the consensus takes depends on how often
        # the simulations agree, and a worker asked for more than there are
        # would wait for them.
        worker = Worker(ctx, "m15", small=True)
        for _ in range(12):
            if ctx.get(f"/api/jobs/{job_id}", "job stats")["job"]["status"] == "completed":
                break
            worker.run(tasks=1)
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        racks = stats["opening_racks"]
        expect(stats["job"]["status"] == "completed", f"the job did not complete: {stats['job']}")
        expect(racks["racks_total"] == 8 and racks["racks_settled"] == 8
               and racks["racks_analyzed"] == 8, f"rack counts: {racks}")
        fewest = int(ctx.psql(
            f"SELECT MIN(results) FROM opening_rack_progress WHERE job_id = '{job_id}'"))
        rows = int(ctx.psql(
            f"SELECT COUNT(*) FROM opening_rack_progress WHERE job_id = '{job_id}' AND settled"))
        expect(rows == 8 and fewest >= 2, f"{rows} racks settled, fewest analyses {fewest}")
        reissues = int(ctx.psql(
            "SELECT COUNT(*) FROM tasks t JOIN opening_rack_requests r ON r.task_id = t.id "
            f"WHERE t.job_id = '{job_id}' AND t.seed >= 8 AND r.racks IS NOT NULL"))
        expect(reissues >= 2, f"{reissues} reissue tasks")
        # Every reissue sent its racks' candidates, and every analysis it
        # stored ranks only those: no more than three moves, each among them.
        without = int(ctx.psql(
            "SELECT COUNT(*) FROM tasks t JOIN opening_rack_requests r ON r.task_id = t.id "
            f"WHERE t.job_id = '{job_id}' AND t.seed >= 8 AND r.candidates IS NULL"))
        expect(without == 0, f"{without} reissues sent no candidates")
        stray = int(ctx.psql(
            "SELECT COUNT(*) FROM position_analysis_records a "
            "JOIN tasks t ON t.id = a.task_id "
            "JOIN opening_rack_requests r ON r.task_id = t.id "
            "JOIN position_analysis_moves m ON m.record_id = a.id "
            f"WHERE a.job_id = '{job_id}' AND t.seed >= 8 AND NOT EXISTS ("
            "  SELECT 1 FROM jsonb_array_elements(r.candidates) WITH ORDINALITY c(moves, i) "
            "  WHERE r.racks[c.i] = a.rack AND c.moves ? m.move)"))
        expect(stray == 0, f"{stray} reissued moves were not among the candidates sent")
        # The job page's task split and consensus stage: two first-pass tasks
        # of four racks, the re-analysis tasks after them, adding up to the
        # job's completed tasks; no open rack left to stand anywhere.
        expect(racks["first_pass_tasks_total"] == 2 and racks["first_pass_tasks_done"] == 2,
               f"first pass: {racks}")
        expect(racks["first_pass_tasks_done"] + racks["reissue_tasks_done"]
               == stats["tasks_completed"] and racks["reissue_tasks_done"] >= 2,
               f"task split: {racks}, {stats['tasks_completed']} completed")
        expect(racks["fewest_open_analyses"] is None and racks["max_results_per_rack"] == 3,
               f"consensus stage: {racks}")
        expect(stats["throughput"] is None or stats["throughput"]["unit"] == "analysis",
               f"throughput unit: {stats['throughput']}")
        log(f"M-15: 8 racks settled after {reissues} reissues, "
            f"{racks['racks_without_consensus']} without a consensus")
    finally:
        remove_small_data(ctx)
        if worker:
            worker.remove()


def case_best_attempt_tables(ctx: Context) -> None:
    """M-19: tables a worker has no room for are skipped, not required."""
    deactivate_everything(ctx)
    remove_small_data(ctx)
    worker = None
    try:
        data = small_data(ctx)
        players = {
            "player1_config_id": create_player(ctx, data, "e2e-ab-best-equity",
                                               {"use_wordmap": True}),
            "player2_config_id": create_player(ctx, data, "e2e-ab-best-score",
                                               {"sort_strategy": "score", "use_wordmap": True}),
        }
        job_id = create_and_activate(ctx, data, games_body(players, 2))
        build_derived(ctx)

        # A reserve no disk can leave free: the wordmap the players ask for is
        # skipped, and the tasks run without it.
        worker = Worker(ctx, "m19", small=True)
        worker.settings = ["diskreserve 1000000"]
        output = worker.run(tasks=2)
        expect("skipping the wordmap" in output,
               f"the worker did not say what it skipped:\n{output[-3000:]}")
        built = [p.name for p in worker.data.rglob("*") if p.suffix in (".wmp", ".rit")]
        expect(built == [], f"the worker built tables it had no room for: {built}")
        expect(completed_claims(ctx, job_id) == 2, "the job completed no tasks without its tables")
        stats = ctx.get(f"/api/jobs/{job_id}", "job stats")
        expect(stats["games"]["units_completed"] == 4, f"games: {stats['games']}")
        skipped = ctx.psql(
            "SELECT string_agg(array_to_string(c.derived_skipped, ','), ' ') FROM task_claims c "
            f"WHERE c.job_id = '{job_id}' AND c.state = 'completed'")
        expect(skipped == "wmp wmp", f"the claims' derived_skipped: {skipped!r}")
        counted = ctx.get(f"/api/admin/jobs/{job_id}/skipped-tables", "skipped tables")
        roles = {row["role"]: row["tasks"] for row in counted}
        expect(roles == {"wmp": 2}, f"the skipped-tables view: {counted}")
        log("M-19: with no room for it, the worker skipped the wordmap, played 4 games "
            "without it, and the job page counts the skips")
    finally:
        remove_small_data(ctx)
        if worker:
            worker.remove()


def case_play_chooser(ctx: Context) -> None:
    """M-21: a PlayChooser player and a simmer that steers its inferences play
    with the data tables their job pins, by a worker that has none of them and
    no opening book: it fetches the tables, simulates the first move, and what
    each player searched is stored."""
    if not plays_play_chooser(ctx):
        log(f"M-21: skipped: MAGPIE {magpie_version(ctx)} is older than "
            f"{PLAY_CHOOSER_MIN_MAGPIE}, the first that plays such a job")
        return
    deactivate_everything(ctx)
    players = play_chooser_players(ctx)
    tables = ctx.psql(
        "SELECT DISTINCT path FROM input_data WHERE id IN ("
        + ",".join(f"'{table}'" for table in data_tables(ctx).values()) + ")").split("\n")
    job_id = create_and_activate(ctx, ctx.data, games_body(
        players, 2, capture_positions=True, min_magpie_version=PLAY_CHOOSER_MIN_MAGPIE))
    worker = Worker(ctx, "m21")
    try:
        for inside in tables:
            (worker.data / inside).unlink()
        shutil.rmtree(worker.data / "books", ignore_errors=True)
        output = worker.run(tasks=1)
        for inside in tables:
            expect(f"fetched {inside} from the server" in output,
                   f"no line says {inside} was fetched:\n{output[-3000:]}")
        if published_book(ctx):
            expect("will simulate its first moves" in output,
                   f"no line says the opening book is missing:\n{output[-3000:]}")
        expect(decline_reasons(ctx, job_id) == [], f"declined: {decline_reasons(ctx, job_id)}")

        # Only PlayChooser solves; the simmer states no solving. Each game's
        # first move is simulated, by either player, for want of a book.
        seen = {}
        for line in ctx.psql("SELECT analysis, COUNT(*) FROM position_analysis_records "
                             f"WHERE job_id = '{job_id}' GROUP BY 1").split("\n"):
            analysis, count = line.split("|")
            seen[analysis] = int(count)
        expect(seen.get("sim", 0) > 0, f"no position was simulated: {seen}")
        expect(seen.get("peg", 0) + seen.get("endgame", 0) > 0,
               f"PlayChooser solved no position: {seen}")
        first = ctx.psql("SELECT DISTINCT analysis FROM position_analysis_records "
                         f"WHERE job_id = '{job_id}' AND turn_number = 0")
        expect(first == "sim", f"the games' first moves, without a book: {first}")
        moves, plies = (int(n) for n in ctx.psql(
            "SELECT (SELECT MAX(n) FROM (SELECT COUNT(*) n FROM position_analysis_moves m "
            "  JOIN position_analysis_records r ON r.id = m.record_id "
            f" WHERE r.job_id = '{job_id}' GROUP BY m.record_id) a), "
            "(SELECT MAX(n) FROM (SELECT COUNT(*) n FROM position_analysis_plies p "
            "  JOIN position_analysis_moves m ON m.id = p.move_id "
            "  JOIN position_analysis_records r ON r.id = m.record_id "
            f" WHERE r.job_id = '{job_id}' GROUP BY p.move_id) b)").split("|"))
        expect(moves <= 5 and plies == 2, f"{moves} moves and {plies} plies kept a position")
        # Weighted by the temperatures: a share on every leave, in order.
        inferred, unshared, out_of_order = (int(n) for n in ctx.psql(
            "SELECT COUNT(*), "
            " COUNT(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(i.leaves) l "
            "                                WHERE NOT l ? 'share')), "
            " COUNT(*) FILTER (WHERE EXISTS (SELECT 1 "
            "   FROM jsonb_array_elements(i.leaves) WITH ORDINALITY a(l, n) "
            "   JOIN jsonb_array_elements(i.leaves) WITH ORDINALITY b(l, n) ON b.n = a.n + 1 "
            "   WHERE (b.l->>'share')::float8 > (a.l->>'share')::float8)) "
            "FROM position_analysis_inference i JOIN position_analysis_records r "
            f"ON r.id = i.record_id WHERE r.job_id = '{job_id}'").split("|"))
        expect(inferred > 0 and unshared == 0 and out_of_order == 0,
               f"{inferred} inferences, {unshared} without shares, {out_of_order} out of order")
        log(f"M-21: positions {', '.join(f'{a} {n}' for a, n in sorted(seen.items()))}; "
            f"{inferred} inferences with shares")
    finally:
        delete_job(ctx, job_id)
        worker.remove()


def case_capture(ctx: Context) -> None:
    """Runs one job of each type through the recording proxy."""
    out = ctx.args.capture_out
    expect(out is not None, "capture needs --capture-out, the directory to write into")
    out.mkdir(parents=True, exist_ok=True)
    deactivate_everything(ctx)
    remove_small_data(ctx)
    recorder = capture_contract.Recorder(out)
    proxy = capture_contract.RecordingProxy(("127.0.0.1", 0), ctx.args.api, recorder).start()
    worker = Worker(ctx, "capture", small=True)
    jobs: List[str] = []

    def one(body: dict, data: dict, needs_build: bool = False) -> None:
        deactivate_everything(ctx)
        jobs.append(create_and_activate(ctx, data, body))
        if needs_build:
            build_derived(ctx)
        worker.run(tasks=1, server=proxy.url)

    try:
        # First, from a worker with no identity yet: the assignment that mints
        # one. A games job capturing positions, so its result carries them,
        # whose players solve their endgames and pre-endgames: the assignment
        # carries the solver keys, and the result positions of all three kinds
        # -- static, pre-endgame and endgame.
        solver = solving_player(ctx)
        one(games_body({"player1_config_id": solver, "player2_config_id": solver}, 2,
                       capture_positions=True), ctx.data)
        expect(worker.uuid() is not None, "the first assignment minted no worker UUID")
        # The same from a PlayChooser player and a steering simmer, whose
        # inferences weigh their leaves.
        one(games_body(play_chooser_players(ctx), 2, capture_positions=True,
                       min_magpie_version=PLAY_CHOOSER_MIN_MAGPIE), ctx.data)
        # Players with a wordmap, so the assignment pins a derived file, and
        # first divergences kept, so the result carries a pair's two positions.
        # Equity against score: the pairs diverge.
        one({"job_type": "game_pairs", **seats(wordmap_players(ctx)), "pairs_per_batch": 2,
             "test_enabled": True, "min_pairs": 1_000_000, "max_pairs": 1_000_000,
             "capture_positions": True, "capture_first_divergence": True}, ctx.data,
            needs_build=True)
        one({"job_type": "opening_rack", "player_config_id": simming_player(ctx),
             "racks_per_batch": 2, "rack_size": 7}, ctx.data)
        small = small_data(ctx)
        one({"job_type": "leave_generation",
             "player_config_id": leave_player(ctx, small, "e2e-small-leave"),
             "num_iterations": 20, "target_rack_counts": [1], "racks_per_task": 50},
            small, needs_build=True)

        # A heartbeat goes out thirty seconds into a task, so the last one is a
        # batch far too big to finish: the contributor is stopped once the
        # heartbeat has been seen. The largest batch job creation allows
        # (10,000 games), with a simming player so it runs for hours -- ten
        # million, as it was, is refused now.
        deactivate_everything(ctx)
        long_players = {"player1_config_id": simming_player(ctx),
                        "player2_config_id": static_players(ctx)["player1_config_id"]}
        jobs.append(create_and_activate(ctx, ctx.data, games_body(long_players, 10_000)))
        process = worker.start(1, server=proxy.url)
        deadline = time.time() + min(120, ctx.remaining())
        while "heartbeat.json" not in recorder.captured and time.time() < deadline:
            time.sleep(1)
        process.send_signal(signal.SIGINT)
        try:
            process.communicate(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()

        missing = recorder.missing()
        expect(not missing, f"not captured: {missing}")
        log(f"captured {len(recorder.captured)} fixtures into {out}")
    finally:
        proxy.stop()
        for job_id in jobs:
            try:
                delete_job(ctx, job_id)
            except seed.SeedError:
                pass  # the small data's own cleanup below takes its job
        remove_small_data(ctx)
        worker.remove()


CASES = {
    "M-1": case_games,
    "M-2": case_pairs,
    "M-3": case_opening_racks,
    "M-4": case_leave,
    "M-5": case_missing_data,
    "M-6": case_version_floor,
    "M-7": case_positions,
    "M-9": case_concurrent,
    "M-10": case_rack_info_table_retired,
    "M-11": case_derived_mismatch,
    "M-12": case_solvers,
    "M-13": case_word_info_table_retired,
    "M-14": case_first_divergences,
    "M-15": case_consensus,
    "M-16": case_inference,
    "M-17": case_solvers_many_threads,
    "M-18": case_movegen_budget,
    "M-19": case_best_attempt_tables,
    "M-20": case_fetched_inputs,
    "M-21": case_play_chooser,
    "capture": case_capture,
}
DEFAULT_CASES = [name for name in CASES if name.startswith("M-")]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--api", default="http://localhost:8080")
    parser.add_argument("--compose-service", default="postgres")
    parser.add_argument("--backend-service", default="backend")
    parser.add_argument("--magpie", type=Path, required=True, help="the magpie binary")
    parser.add_argument("--magpie-root", type=Path, required=True,
                        help="the MAGPIE checkout: its data/, testdata/ and download_data.sh")
    parser.add_argument("--workdir", type=Path, default=Path(".e2e-worker"))
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--tasks", type=int, default=2, help="tasks per job in M-1..M-4")
    parser.add_argument("--cases", default=",".join(DEFAULT_CASES),
                        help=f"comma-separated, from {', '.join(CASES)} (default: every M case)")
    parser.add_argument("--github-fixture-port", type=int, default=None,
                        help="serve the GitHub stand-in M-10 and capture import from here")
    parser.add_argument("--github-fixture-host", default="127.0.0.1",
                        help="address to bind the stand-in to (0.0.0.0 for a containerised "
                             "backend)")
    parser.add_argument("--capture-out", type=Path, default=None,
                        help="capture: where to write the contract fixtures")
    args = parser.parse_args()

    selected = [name.strip() for name in args.cases.split(",") if name.strip()]
    unknown = [name for name in selected if name not in CASES]
    if unknown:
        parser.error(f"unknown cases {unknown}; known: {', '.join(CASES)}")
    expect(args.magpie.is_file(), f"no MAGPIE binary at {args.magpie}")
    expect((args.magpie_root / "data" / "lexica").is_dir(),
           f"{args.magpie_root}/data is not a download_data.sh install")

    if args.github_fixture_port is not None:
        GitHubStandIn((args.github_fixture_host, args.github_fixture_port),
                      small_tarball(args.magpie_root))
        log(f"GitHub stand-in on {args.github_fixture_host}:{args.github_fixture_port}")

    seed_args = seed.build_parser().parse_args([
        "--api", args.api, "--compose-service", args.compose_service,
        "--backend-service", args.backend_service, "--magpie-root", str(args.magpie_root),
        "--username", "e2e", "--email", "e2e@example.invalid",
        "--password", "an end-to-end passphrase, long enough 42!",
    ])
    seed_args.tarball_date = seed.default_tarball_date(args.magpie_root)
    expect(seed_args.tarball_date is not None, "no DATA_VERSION in the MAGPIE checkout")

    client = seed.Client(args.api)
    seed.sign_in(client, seed_args)
    seed.import_input_data(client, seed_args)
    ctx = Context(args, client, seed_args)
    ctx.data = seed.input_data_ids(client, seed_args)
    ctx.winpct = seed.winpct_for(ctx.get("/api/admin/input-data", "input data"),
                                 seed_args.letterdist)
    expect(ctx.winpct is not None, "the imported data has no win% model")

    timings = []
    for name in selected:
        log(f"--- {name} ---")
        started = time.time()
        ctx.deadline = started + CASE_TIMEOUT
        CASES[name](ctx)
        timings.append((name, time.time() - started))
        log(f"{name}: passed in {timings[-1][1]:.0f}s")

    errors = subprocess.run(
        ["docker", "compose", "logs", "--no-color", args.backend_service],
        cwd=seed.REPO_ROOT, capture_output=True, text=True,
    ).stdout
    serious = [line for line in errors.splitlines() if '"level":"ERROR"' in line or " ERROR " in line]
    expect(not serious, "backend logged errors:\n" + "\n".join(serious[-20:]))
    shutil.rmtree(args.workdir, ignore_errors=True)
    for name, seconds in timings:
        log(f"  {name:8} {seconds:6.0f}s")
    log(f"passed: {', '.join(selected)}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (Failure, seed.SeedError) as err:
        print(f"[e2e] FAILED: {err}", file=sys.stderr)
        sys.exit(1)
    except requests.RequestException as err:
        print(f"[e2e] cannot reach the backend: {err}", file=sys.stderr)
        sys.exit(1)
