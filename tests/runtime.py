"""Exercise actual SP if WEX_RUNTIME and WEX_GRID are supplied."""
import errno
import hashlib
import json
import sqlite3
import shutil
import time
from contextlib import closing, contextmanager
import os
from pathlib import Path
import subprocess
import unittest

import readonly as api

RUNTIME = os.getenv("WEX_RUNTIME")
GRID = os.getenv("WEX_GRID")


def snapshot(root):
    files, locks = {}, {}
    for path in root.rglob("*"):
        if path.is_file():
            target = locks if path.name == ".graph-transaction.lock" else files
            target[path.relative_to(root)] = path.read_bytes()
    return files, locks


class Runtime(unittest.TestCase):
    setUp = api.ReadOnly.setUp
    client = api.ReadOnly.client
    query = api.ReadOnly.query
    preflight = api.ReadOnly.preflight

    def register(self):
        for name, source in [("a", "alpha"), ("b", "beta")]:
            directory = self.root / name
            (directory / "layout.json").unlink()
            (directory / ".nexus-source").write_text(source)

    def prepare(self):
        self.register()
        grid = Path(GRID).read_bytes()
        # Only the pinned four-case example may be stepped in this test.
        self.assertEqual(hashlib.sha256(grid.replace(b"\r\n", b"\n")).hexdigest(),
                         "7627028f8dbc4ea48d9d10cbd4076aefe3164cd01691b60fafeed3951e7e2762")

        def sp(folder, action, *args, data=b""):
            result = subprocess.run([RUNTIME, self.root / folder, action, *args],
                                    input=data, capture_output=True, check=True, timeout=15)
            return json.loads(result.stdout)

        return sp, grid

    @unittest.skipUnless(RUNTIME and GRID, "set WEX_RUNTIME and WEX_GRID")
    def test_rebind_moved_plan(self):
        sp, grid = self.prepare()
        sp("a", "research-create", "layout", data=grid)
        original = self.root / "a"
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=True, generation=1, directory_id=api.directory_id(original))
        access.write_text(json.dumps({"run-01": grant}))
        with api.service(self.root, RUNTIME, access) as address:
            client = self.client(address)
            first = self.query(client, api.A, api.VIEWER)
            moved = original.rename(self.root / "moved plan")
            shutil.copytree(moved, original)
            self.assertEqual(self.query(client, api.A, api.VIEWER, 409), b"verify_identity")
            grant.update(directory=str(moved.resolve()), generation=2)
            access.write_text(json.dumps({"run-01": grant}))
            rebound = self.query(client, api.A, api.VIEWER)
            self.assertEqual(first["status"], rebound["status"])
            self.assertEqual(rebound["generation"], "2")
        # A fresh service must reject a clone even when it has the same marker and plan.
        saved = moved.rename(self.root / "saved")
        shutil.copytree(saved, moved)
        with api.service(self.root, RUNTIME, access) as address:
            client = self.client(address)
            for path in [api.A, "/progress/run-01", "/research-queue-status/run-01",
                         "/research-window/run-01/0"]:
                self.assertEqual(self.query(client, path, api.VIEWER, 409), b"verify_identity")
        moved.rename(self.root / "clone")
        saved.rename(moved)
        # Leave the original path unavailable to prove the configured path is used.
        original.rename(self.root / "copy")
        before, _ = snapshot(self.root)
        with api.service(self.root, RUNTIME, access) as address:
            self.assertEqual(self.query(self.client(address), api.A, api.VIEWER), rebound)
        self.assertEqual(snapshot(self.root)[0], before)

    @unittest.skipUnless(RUNTIME and GRID, "set WEX_RUNTIME and WEX_GRID")
    def test_transaction_lock(self):
        sp, grid = self.prepare()
        sp("a", "research-create", "layout", data=grid)
        # Only touch the test-owned lock after the setup process has exited.
        lock = self.root / "a" / ".graph-transaction.lock"
        if os.name == "nt":
            self.assertTrue(lock.is_file())
            lock.unlink()
        before, locks = snapshot(self.root)
        self.assertEqual(locks, {})
        with api.service(self.root, RUNTIME) as address:
            client = self.client(address)
            expected = self.query(client, api.A, api.VIEWER)
            self.assertEqual(snapshot(self.root)[0], before)
            if os.name == "nt":
                self.assertEqual(lock.read_bytes(), b"")
                lock.write_bytes(b"preserve")
                self.assertEqual(self.query(client, api.A, api.VIEWER), expected)
                self.assertEqual(lock.read_bytes(), b"preserve")
                try:
                    lock.chmod(0o444)
                    self.assertEqual(self.query(client, api.A, api.VIEWER, 502),
                                     b"runtime_failed")
                finally:
                    lock.chmod(0o600)
                self.assertEqual(self.query(client, api.A, api.VIEWER), expected)
                self.assertEqual(lock.read_bytes(), b"preserve")
            else:
                self.assertFalse(lock.exists())
        self.assertEqual(snapshot(self.root)[0], before)

    @unittest.skipUnless(RUNTIME and GRID, "set WEX_RUNTIME and WEX_GRID")
    def test_retry_in_isolation(self):
        # One journal and one trusted writer per temporary layout.
        sp, grid = self.prepare()
        folder = "a"
        sp(folder, "research-create", "layout", data=grid)
        journal = self.root / "requests.db"
        def initialize(path):
            with closing(sqlite3.connect(path)) as db:
                db.execute("CREATE TABLE requests (key TEXT PRIMARY KEY, digest TEXT, "
                       "revision TEXT, target INTEGER, receipt TEXT)")

        initialize(journal)

        def step(key, start, lose_receipt=False):
            digest = hashlib.sha256(grid + f":{folder}:layout:step:{start}".encode()).hexdigest()
            with closing(sqlite3.connect(journal)) as db:
                db.execute("BEGIN IMMEDIATE")
                old = db.execute("SELECT digest, receipt FROM requests WHERE key=?", (key,)).fetchone()
                if old:
                    if old[0] != digest:
                        raise ValueError("key conflict")
                    return json.loads(old[1]) if old[1] else None
                if db.execute("SELECT 1 FROM requests WHERE receipt IS NULL").fetchone():
                    raise RuntimeError("unknown outcome")
                revision = sp(folder, "research-status", "layout")
                self.assertEqual(revision["submitted"], start)
                window = sp(folder, "research-window", "layout", str(start))
                self.assertEqual(window["start"], start)
                self.assertIsNone(window["batch"])
                target = start + window["count"]
                db.execute("INSERT INTO requests VALUES (?, ?, ?, ?, NULL)",
                           (key, digest, json.dumps(revision), target))
                db.commit()
                result = sp(folder, "research-local-step", "layout", "128")
                if lose_receipt:
                    return None
                self.assertEqual(result["completed"], target)
                db.execute("UPDATE requests SET receipt=? WHERE key=?", (json.dumps(result), key))
                db.commit()
                return result

        self.assertEqual(step("first", 0)["completed"], 3)
        self.assertEqual(step("first", 0)["completed"], 3)
        self.assertEqual(sp(folder, "research-status", "layout")["completed"], 3)
        with self.assertRaises(ValueError):
            step("first", 3)
        self.assertEqual(step("continue", 3)["completed"], 4)
        self.assertEqual(step("first", 0)["completed"], 3)

        # Separate journal and plan for a crash before recording the receipt.
        journal = self.root / "unknown.db"
        initialize(journal)
        folder = "b"
        sp(folder, "research-create", "layout", data=grid)
        self.assertIsNone(step("lost", 0, lose_receipt=True))
        self.assertIsNone(step("lost", 0))
        with self.assertRaises(RuntimeError):
            step("continue", 3)
        self.assertEqual(sp(folder, "research-status", "layout")["completed"], 3)

    @unittest.skipUnless(RUNTIME and GRID, "set WEX_RUNTIME and WEX_GRID")
    def test_real_runtime(self):
        sp, grid = self.prepare()
        for folder in ["a", "b"]:
            sp(folder, "research-create", "layout", data=grid)
            sp(folder, "research-queue-create", "demo",
               data=b'{"plans":["layout"],"budget":4}')
        sp("a", "research-local-step", "layout", "128")
        runs = self.root / "runs.json"
        entries = json.loads(runs.read_bytes())
        for entry in entries[:2]:
            entry["provider"] = "wex-sp"
        runs.write_text(json.dumps(entries))
        before, locks = snapshot(self.root)
        with api.service(self.root, RUNTIME, runs=runs, approval=True) as address:
            client = self.client(address)
            for _ in range(2):
                plan = self.query(client, api.A, api.VIEWER)["status"]
                self.assertEqual((plan["completed"], plan["total"], plan["finished"]), (3, 4, False))
            self.assertEqual(self.query(client, api.B, api.OWNER)["status"]["submitted"], 0)
            progress = self.query(client, "/progress/run-01", api.VIEWER)["status"]
            self.assertEqual(progress["summary"]["without_terminal_state"], 1)
            self.assertFalse(progress["finished"])
            queue = self.query(client, "/research-queue-status/run-01", api.VIEWER)["status"]
            self.assertNotIn("submitted", queue)
            self.assertFalse(queue["blocked"])
            self.assertEqual(queue["plans"], [plan])
            for route in ["/research-queue-status/run-02", "/research-window/run-02/0"]:
                self.query(client, route, api.VIEWER, 403)
            window = "/research-window/run-01/"
            self.assertIsNone(self.query(client, window + "3", api.VIEWER)["status"]["batch"])
            batch = self.query(client, window + "0", api.VIEWER)["status"]["batch"]
            self.assertEqual(len(batch["cases"]), 3)
            self.query(client, window + "-1", api.VIEWER, 404)
            self.query(client, window + "4", api.VIEWER, 502)

            # Use the same published composition across both real adapters.
            catalog = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]
            overview = {run: next(item["request"] for item in items
                                  if item["description"]["contract"]["name"] == "composition.overview")
                        for run, items in catalog.items()}
            calls = [overview[run] for run in ("run-01", "run-03", "run-02", "run-01")]
            base = self.approve_batch(client, calls)
            self.query(client, base + "/execute", api.VIEWER, 404, "POST")
            results = self.query(client, base + "/execute", api.OWNER, 200, "POST")["results"]
            self.assertEqual([r["request"] for r in results], calls)
            self.assertEqual([r["provider"] for r in results], ["wex-sp", "counts", "wex-sp", "wex-sp"])
            for i, call in enumerate(calls):
                direct = self.query(client, call["path"], api.OWNER)
                for receipt in (direct, results[i]):
                    self.assertIsInstance(receipt["status"].pop("read_at_ms"), int)
                self.assertEqual(results[i], dict(direct, index=i))
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
        after, new_locks = snapshot(self.root)
        self.assertEqual(before, after)
        print("transaction locks before/after:", list(locks), list(new_locks),
              "content changed:", locks != new_locks)

        # Explicit test setup only. A fresh instruction may advance the plan.
        self.assertEqual(sp("a", "research-local-step", "layout", "128")["completed"], 4)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_queue_scope_and_consistency(self):
        self.register()
        binary = self.root / "stub"
        plan = dict(id="layout", total=4, completed=2, failed=1, interrupted=1,
                    submitted=4, finished=True)
        queue = dict(id="demo", total=4, completed=2, failed=1, interrupted=1,
                     finished=True, blocked=True, plans=[plan])
        with api.service(self.root, binary) as address:
            client = self.client(address)

            def read(expected, **changes):
                body = json.dumps(dict(queue, **changes))
                binary.write_text("#!/bin/sh\necho '" + body + "'\n")
                binary.chmod(0o700)
                return self.query(client, "/research-queue-status/run-01", api.VIEWER, expected)

            status = read(200)["status"]
            self.assertTrue(status["blocked"])
            self.assertTrue(status["finished"])
            self.assertNotIn("submitted", status)
            self.assertEqual(read(502, blocked=False), b"invalid_status")
            self.assertEqual(read(502, finished=False), b"invalid_status")
            self.assertEqual(read(502, plans=[plan, dict(plan, id="other")]), b"invalid_status")
            self.assertEqual(read(409, plans=[dict(plan, id="other")]), b"verify_identity")

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_join_reads_once_and_checks_access(self):
        self.register()
        config = self.root / "recipes.json"
        items = json.loads(Path("compositions.json").read_bytes())
        items.insert(0, dict(id="report", label="report", steps=[dict(join=["brief", "exceptions"])]))
        items.insert(0, dict(id="bundle", label="bundle", steps=[dict(join=["digest", "brief"])]))
        items.insert(1, dict(id="digest", label="digest",
                             steps=[dict(organize="report", inputs=["exceptions", "brief"])]))
        config.write_text(json.dumps(items))
        access = self.root / "access.json"
        access.write_text(json.dumps({"run-01": dict(generation=1, owner=True,
                                                   viewer=["progress", "read-counts"])}))
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo call >> "$1/calls"
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        calls = self.root / "a" / "calls"
        with api.service(self.root, binary, access, compositions=config, reload=True, approval=True) as address:
            client = self.client(address)
            path = "/compositions/report/run-01"
            self.assertNotIn("report", self.query(client, "/capabilities", api.VIEWER)["compositions"])
            self.query(client, path, api.VIEWER, 403)
            def discover():
                return self.query(client, "/capabilities", api.OWNER)["compositions"]["report"]
            first = discover()
            self.assertFalse(calls.exists())
            result = self.query(client, path, api.OWNER)
            self.assertEqual(calls.read_text().splitlines(), ["call"])
            self.assertEqual(first["branches"], {"brief": "describe", "exceptions": "exceptions"})
            self.assertEqual(result["composition"]["branches"], first["branches"])
            self.assertEqual(set(result["status"]["branches"]), set(first["branches"]))
            for name, text in result["status"]["branches"].items():
                single = self.query(client, "/compositions/" + name + "/run-01", api.OWNER)
                self.assertEqual(single["status"]["description"], text)
                self.assertEqual(single["status"]["summary"], result["status"]["summary"])
            bundle = "/invoke/composition.bundle/1/run-01"
            self.query(client, bundle, api.VIEWER, 403)
            nested = self.query(client, bundle, api.OWNER)
            self.assertEqual(len(calls.read_text().splitlines()), 4)
            self.assertEqual(nested["composition"]["branches"]["digest"], "report")
            def inspect_bundle():
                catalog = self.query(client, "/capabilities/all", api.OWNER)
                entry = next(item for item in catalog["contracts_by_run"]["run-01"]
                             if item["request"]["path"] == bundle)
                plan = self.preflight(client, [entry["request"]], token=api.OWNER, path="/plans/prepare")
                review = self.query(client, "/plans/" + plan["id"] + "/review", api.APPROVER)
                self.assertEqual(review["calls"], [entry])
                graph = entry["composition"]["dependencies"]
                self.assertEqual(set(graph), {"digest", "brief", "exceptions"})
                self.assertEqual(graph["digest"]["inputs"], ["exceptions", "brief"])
                for name, node in graph.items():
                    self.assertEqual(node["revision"], catalog["compositions"][name]["revision"])
                    self.assertEqual(node["label"], catalog["compositions"][name]["label"])
                return entry["composition"]

            original = inspect_bundle()
            self.assertEqual(original, nested["composition"])
            texts = result["status"]["branches"]
            self.assertEqual(nested["status"]["branches"]["digest"],
                             items[-1]["label"] + "：" + texts["exceptions"] + "\n" +
                             items[-2]["label"] + "：" + texts["brief"])
            items[-1]["label"] = "updated"
            config.write_text(json.dumps(items))
            deadline = time.monotonic() + 4
            while discover()["revision"] == first["revision"]:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.05)
            updated = inspect_bundle()
            self.assertEqual(original["dependencies"]["brief"], updated["dependencies"]["brief"])
            self.assertNotEqual(original["dependencies"]["digest"]["revision"],
                                updated["dependencies"]["digest"]["revision"])
            client.request("GET", path, headers={"Authorization": f"Bearer {api.OWNER}",
                           "X-Nexus-Composition-Revision": first["revision"]})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())
            client.request("GET", bundle, headers={"Authorization": f"Bearer {api.OWNER}",
                           "X-Nexus-Composition-Revision": nested["composition"]["revision"]})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())
            self.assertEqual(len(calls.read_text().splitlines()), 4)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_provider_restart_rejects_pending_request(self):
        self.register()
        config = self.root / "providers.json"
        config.write_text('["wex-sp"]')
        folder = self.root / "a"
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
touch "$1/started"
while [ ! -f "$1/release" ]; do sleep 0.02; done
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        with api.service(self.root, binary, providers=config) as address:
            discovery = self.client(address)
            pending = self.client(address)
            pending.timeout = 6
            path = "/progress/run-01"
            pending.request("GET", path, headers={"Authorization": f"Bearer {api.OWNER}"})
            deadline = time.monotonic() + 4
            try:
                while not (folder / "started").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                for enabled in [[], ["wex-sp"]]:
                    config.write_text(json.dumps(enabled))
                    while bool(self.query(discovery, "/capabilities", api.OWNER)["runs"]) != bool(enabled):
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.04)
            finally:
                (folder / "release").touch()
            response = pending.getresponse()
            self.assertEqual(response.status, 409)
            self.assertEqual(response.read(), b"stale_response")
            self.query(discovery, path, api.OWNER)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_compute_restart_rejects_only_dependent_requests(self):
        self.register()
        config = self.root / "compute.json"
        config.write_text("true")
        folder = self.root / "a"
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo "$2" >> "$1/started"
while [ ! -f "$1/release" ]; do sleep 0.02; done
plan='{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
if [ "$2" = research-queue-status ]; then
    echo '{"id":"demo","completed":3,"failed":0,"interrupted":0,"total":4,"finished":false,"blocked":false,"plans":['"$plan"']}'
else
    echo "$plan"
fi
""")
        binary.chmod(0o700)
        with api.service(self.root, binary, primary=config) as address:
            discovery = self.client(address)
            paths = {
                "/invoke/composition.overview/1/run-01": 409,
                "/read-counts/run-01": 409,
                api.A: 200,
                "/research-queue-status/run-01": 200,
            }
            pending = {}
            for path in paths:
                worker = self.client(address)
                worker.timeout = 6
                worker.request("GET", path, headers={"Authorization": f"Bearer {api.OWNER}"})
                pending[path] = worker
            deadline = time.monotonic() + 4
            started = folder / "started"
            try:
                while not started.exists() or len(started.read_text().splitlines()) < len(paths):
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                for enabled in [False, True]:
                    config.write_text(json.dumps(enabled))
                    while self.query(discovery, "/runtime/services", api.OWNER)["primary_enabled"] != enabled:
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.04)
            finally:
                (folder / "release").touch()
            for path, worker in pending.items():
                response = worker.getresponse()
                body = response.read()
                self.assertEqual(response.status, paths[path], path)
                if response.status == 409:
                    self.assertEqual(body, b"stale_response")
                else:
                    value = json.loads(body)
                    self.assertEqual(value["status"]["completed"], 3)
                    self.assertNotIn("request", value)
            self.assertCountEqual(started.read_text().splitlines(),
                                  ["research-status"] * 3 + ["research-queue-status"])
            for path, expected in paths.items():
                if expected == 409:
                    self.query(discovery, path, api.OWNER)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_live_composition_reload(self):
        self.register()
        config = self.root / "recipes.json"
        shutil.copyfile("compositions.json", config)
        folder = self.root / "a"
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
touch "$1/started-$$"
while [ ! -f "$1/release" ]; do sleep 0.02; done
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        with api.service(self.root, binary, compositions=config, reload=True) as address:
            discovery = self.client(address)
            recipe, progress = self.client(address), self.client(address)
            brief = self.query(discovery, "/capabilities", api.OWNER)["compositions"]["brief"]
            unchanged = self.client(address)
            path = "/compositions/overview/run-01"
            headers = {"Authorization": f"Bearer {api.OWNER}"}
            recipe.request("GET", path, headers=headers)
            unchanged.request("GET", "/compositions/brief/run-01", headers=headers)
            progress.request("GET", "/progress/run-01", headers=headers)
            deadline = time.monotonic() + 2.5
            try:
                while len(list(folder.glob("started-*"))) < 3:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                candidate = config.with_suffix(".tmp")
                definitions = json.loads(config.read_bytes())
                candidate.write_text(json.dumps([r for r in definitions if r["id"] != "overview"]))
                candidate.replace(config)
                while "overview" in self.query(discovery, "/capabilities", api.OWNER)["compositions"]:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.04)
            finally:
                (folder / "release").touch()
            response = recipe.getresponse()
            self.assertEqual(response.status, 409)
            self.assertEqual(response.read(), b"stale_response")
            response = unchanged.getresponse()
            body = response.read()
            self.assertEqual(response.status, 200, body)
            self.assertEqual(json.loads(body)["composition"],
                             dict(id="brief", revision=brief["revision"], steps=brief["steps"]))
            response = progress.getresponse()
            self.assertEqual(response.status, 200, response.read())
            self.query(discovery, path, api.OWNER, 404)
    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_timed_out_policy_reads_remain_bounded(self):
        access = self.root / "access.json"
        os.mkfifo(access)
        with api.service(self.root, access=access) as address:
            client = self.client(address)
            with os.fdopen(os.open(access, os.O_RDWR | os.O_NONBLOCK), "wb"):
                readers = [self.client(address) for _ in range(8)]
                for reader in readers:
                    reader.request("GET", "/capabilities", headers={"Authorization": f"Bearer {api.OWNER}"})
                for reader in readers:
                    response = reader.getresponse()
                    self.assertEqual(response.status, 503, response.read())
                access.unlink()
                access.write_text(json.dumps({"run-01": dict(owner=True, viewer=True, generation=1)}))
                # The timed-out workers still hold their slots. A ninth
                # policy read must not start even though the new file is ready.
                self.query(client, api.A, api.VIEWER, 503)
                self.query(client, "/runtime/services", api.OWNER)
            deadline = time.monotonic() + 2
            while True:
                client.request("GET", api.A, headers={"Authorization": f"Bearer {api.VIEWER}"})
                response = client.getresponse()
                body = response.read()
                if response.status == 200:
                    break
                self.assertEqual(response.status, 503, body)
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.01)

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_stalled_policy_timeout_and_recovery(self):
        access = self.root / "access.json"
        policy = json.dumps({"run-01": dict(owner=True, viewer=True, generation=1)})
        access.write_text(policy)
        with api.service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", api.PLANNER)["contracts_by_run"]
            call = catalog["run-01"][0]["request"]
            receipt = self.preflight(client, [call], token=api.PLANNER, path="/plans/prepare")
            base = "/plans/" + receipt["id"]
            access.unlink()
            os.mkfifo(access)
            with os.fdopen(os.open(access, os.O_RDWR | os.O_NONBLOCK), "wb") as gate:
                requests = [("/capabilities/all", api.PLANNER), (base + "/review", api.APPROVER),
                            ("/plans/pending", api.APPROVER), (api.A, api.VIEWER)]
                clients = []
                for path, token in requests:
                    reader = self.client(address)
                    reader.request("GET", path, headers={"Authorization": f"Bearer {token}"})
                    clients.append(reader)
                for reader in clients:
                    response = reader.getresponse()
                    self.assertEqual(response.status, 503)
                    self.assertEqual(response.read(), b"access_unavailable")
                access.unlink()
                access.write_text(policy)
                # New reads must not depend on completion of timed-out workers.
                self.assertFalse(self.query(client, base + "/review", api.APPROVER)["approved"])
                self.query(client, api.A, api.VIEWER)
                gate.write(b"{}")
            self.query(client, base + "/status", api.PLANNER)


    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_cancel_during_pending_policy_read(self):
        access = self.root / "access.json"
        policy = json.dumps({"run-01": dict(owner=True, viewer=True, generation=1)})
        access.write_text(policy)
        with api.service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", api.PLANNER)["contracts_by_run"]
            call = catalog["run-01"][0]["request"]
            receipt = self.preflight(client, [call], token=api.PLANNER, path="/plans/prepare")
            base = "/plans/" + receipt["id"]
            # Gate just the inbox policy read. Opening the writer proves the
            # reader has reached the pipe without relying on scheduling delays.
            access.unlink()
            os.mkfifo(access)
            inbox = self.client(address)
            inbox.request("GET", "/plans/pending", headers={"Authorization": f"Bearer {api.APPROVER}"})
            with self.policy_writer(access) as gate:
                access.unlink()
                access.write_text(policy)
                self.query(client, base + "/cancel", api.PLANNER, 200, "POST")
                fresh = self.preflight(client, [call], token=api.PLANNER, path="/plans/prepare")
                gate.write(policy)
            response = inbox.getresponse()
            self.assertEqual(response.status, 200)
            self.assertEqual(json.loads(response.read()), {"pending": []})
            rows = self.query(client, "/plans/pending", api.APPROVER)["pending"]
            self.assertEqual([row["id"] for row in rows], [fresh["id"]])
            self.query(client, base + "/review", api.APPROVER, 404)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_pending_policy_isolation(self):
        self.register()
        binary = self.root / "stub"
        binary.write_text('#!/bin/sh\ntouch "$1/started"\nexit 1\n')
        binary.chmod(0o700)
        access = self.root / "access.json"
        grants = {run: dict(owner=True, viewer=False, generation=1) for run in ("run-01", "run-02")}
        access.write_text(json.dumps(grants))
        with api.service(self.root, binary, access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]
            def ids():
                return [p["id"] for p in self.query(client, "/plans/pending", api.APPROVER)["pending"]]

            plans = [self.preflight(client, [catalog[run][0]["request"]], token=api.OWNER,
                                    path="/plans/prepare")["id"] for run in grants]
            self.assertEqual(ids(), plans)
            access.write_text("{")
            self.query(client, "/plans/pending", api.OWNER, 401)
            self.query(client, "/plans/pending", api.APPROVER, 503)
            access.write_text(json.dumps(grants))
            self.assertEqual(ids(), plans)
            grants["run-01"].update(owner=False, generation=2)
            access.write_text(json.dumps(grants))
            self.assertEqual(ids(), plans[1:])
            self.query(client, "/plans/" + plans[1] + "/review", api.APPROVER)
            for folder in ("a", "b"):
                self.assertFalse((self.root / folder / "started").exists())

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_mixed_batch_provider_restart_isolation(self):
        self.register()
        runs = self.root / "runs.json"
        entries = json.loads(runs.read_bytes())
        entries[0]["provider"] = "wex-sp"
        runs.write_text(json.dumps([entries[0], entries[2]]))
        providers = self.root / "providers.json"
        providers.write_text('["wex-sp","counts"]')
        with api.service(self.root, self.batch_binary(), runs=runs, providers=providers, approval=True) as address:
            client = self.client(address)

            def overview():
                catalog = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]
                return {run: next(item["request"] for item in items
                                  if item["description"]["contract"]["name"] == "composition.overview")
                        for run, items in catalog.items()}

            original = overview()
            sp, counts = original["run-01"], original["run-03"]
            mixed = self.approve_batch(client, [sp, counts, sp])
            review = self.query(client, mixed + "/review", api.APPROVER)
            self.assertEqual(review["providers"], {"run-01": "wex-sp", "run-03": "counts"})
            self.assertEqual(review["generation_by_run"], {"run-01": "static", "run-03": "static"})
            self.assertNotIn(str(self.root), json.dumps(review))
            unaffected = self.approve_batch(client, [sp])
            stale = self.approve_batch(client, [counts])
            pending, _ = self.reviewed_plan(client, [counts])
            marker = self.root / "a/started"
            hold = self.root / "a/hold"
            hold.touch()
            worker = self.client(address)
            worker.timeout = 6
            worker.request("POST", mixed + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            try:
                deadline = time.monotonic() + 4
                while not marker.exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                for enabled in (False, True):
                    temp = providers.with_suffix(".tmp")
                    temp.write_text(json.dumps(["wex-sp", "counts"] if enabled else ["wex-sp"]))
                    temp.replace(providers)
                    while True:
                        current = overview()
                        self.assertEqual(current["run-01"], sp)
                        if ("run-03" in current) == enabled:
                            break
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.04)
            finally:
                hold.unlink()
            response = worker.getresponse()
            self.assertEqual((response.status, response.read()), (409, b"stale_response"))
            self.assertEqual(marker.read_text().splitlines(), ["invoked"])
            self.assertNotEqual(current["run-03"], counts)
            self.query(client, mixed + "/execute", api.OWNER, 404, "POST")
            self.query(client, pending + "/review", api.APPROVER, 409)
            self.query(client, stale + "/execute", api.OWNER, 409, "POST")
            self.preflight(client, [counts], 409, api.OWNER)
            fresh = self.approve_batch(client, [current["run-03"]])
            for base, call in [(unaffected, sp), (fresh, current["run-03"])]:
                result = self.query(client, base + "/execute", api.OWNER, 200, "POST")["results"]
                self.assertEqual([item["request"] for item in result], [call])
            self.assertEqual(marker.read_text().splitlines(), ["invoked", "invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_late_approval_cannot_revive_removed_plan(self):
        with self.batch_service() as (client, access, policy, calls):
            for action in ("cancel", "reject", "execute"):
                with self.subTest(action=action):
                    base, headers = self.reviewed_plan(client, calls)
                    delayed = self.client(f"{client.host}:{client.port}")
                    access.unlink()
                    os.mkfifo(access)
                    delayed.request("POST", base + "/approve", headers=headers)
                    with self.policy_writer(access) as gate:
                        access.unlink()
                        access.write_text(json.dumps(policy))
                        if action == "execute":
                            # A separate approver connection finishes first.
                            client.request("POST", base + "/approve", headers=headers)
                            response = client.getresponse()
                            self.assertEqual(response.status, 200, response.read())
                        token = api.APPROVER if action == "reject" else api.OWNER
                        self.query(client, base + "/" + action, token, 200, "POST")
                        fresh, _ = self.reviewed_plan(client, calls)
                        gate.write(json.dumps(policy))
                    response = delayed.getresponse()
                    self.assertEqual((response.status, response.read()), (404, b"unknown_plan"))
                    self.query(client, base + "/status", api.OWNER, 404)
                    self.query(client, base + "/execute", api.OWNER, 404, "POST")
                    self.assertFalse(self.query(client, fresh + "/status", api.OWNER)["approved"])
                    self.query(client, fresh + "/cancel", api.OWNER, 200, "POST")
                    if action != "execute":
                        self.assertFalse(list(self.root.glob("*/started")))
            for folder in ("a", "b"):
                self.assertEqual((self.root / folder / "started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_full_queue_rechecks_incoming_plan_during_reclamation(self):
        with self.batch_service() as (client, access, policy, calls):
            policy["run-01"] = dict(policy["run-01"], viewer=True)
            access.write_text(json.dumps(policy))
            path = "/plans/prepare"

            def prepare(call, token=api.OWNER):
                receipt = self.preflight(client, [call], token=token, path=path)
                return "/plans/" + receipt["id"]

            viewer = prepare(calls[0], api.VIEWER)
            capacity = self.query(client, "/capabilities/all", api.OWNER)["invocation"]["batch"]["max_pending"]
            valid = [prepare(calls[0]) for _ in range(capacity - 1)]
            obsolete = prepare(calls[1])

            def submit_across_change(replacement, expected):
                access.unlink()
                os.mkfifo(access)
                client.request("POST", path, json.dumps({"calls": [calls[1]]}), {
                    "Authorization": f"Bearer {api.OWNER}", "Content-Type": "application/json"})
                with self.policy_writer(access) as gate:
                    # The initial check sees run-02. Reclamation reads the
                    # replacement after that check has already succeeded.
                    access.unlink()
                    access.write_text(replacement)
                    gate.write(json.dumps(policy))
                response = client.getresponse()
                self.assertEqual((response.status, response.read()), expected)

            submit_across_change("{", (503, b"access_unavailable"))
            access.write_text(json.dumps(policy))
            self.query(client, obsolete + "/status", api.OWNER)
            self.preflight(client, [calls[0]], 429, api.OWNER, path)
            submit_across_change(json.dumps({"run-01": policy["run-01"]}), (409, b"stale_response"))
            self.query(client, obsolete + "/status", api.OWNER, 404)
            self.query(client, viewer + "/status", api.VIEWER)
            valid.append(prepare(calls[0]))
            self.preflight(client, [calls[0]], 429, api.OWNER, path)
            inbox = self.query(client, "/plans/pending", api.APPROVER)["pending"]
            self.assertCountEqual(["/plans/" + row["id"] for row in inbox], [viewer, *valid])
            self.assertFalse(list(self.root.glob("*/started")))

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_repeated_batch_shares_only_exact_definitions(self):
        with self.batch_service() as (client, _, _, calls):
            sequence = [calls[0], calls[1], calls[0], calls[0]] * 8
            self.preflight(client, sequence + calls[:1], 400, api.OWNER)
            stale = dict(calls[0], headers={**calls[0]["headers"], "X-Nexus-Binding": "old"})
            self.preflight(client, sequence[:-1] + [stale], 409, api.OWNER)
            self.assertFalse(list(self.root.glob("*/started")))
            base = self.approve_batch(client, sequence)
            review = self.query(client, base + "/review", api.APPROVER)
            self.assertEqual([item["request"] for item in review["calls"]], sequence)
            results = self.query(client, base + "/execute", api.OWNER, 200, "POST")["results"]
            self.assertEqual([item["request"] for item in results], sequence)
            self.assertEqual([item["index"] for item in results], list(range(len(sequence))))
            for folder, count in [("a", 24), ("b", 8)]:
                self.assertEqual((self.root / folder / "started").read_text().splitlines(), ["invoked"] * count)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_shared_run_grant_revocation_stops_later_operations(self):
        with self.batch_service() as (client, access, policy, _):
            both = ["progress", "read-counts", "research-status"]
            policy["run-01"] = dict(policy["run-01"], owner=both)
            access.write_text(json.dumps(policy))

            def requests():
                entries = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]["run-01"]
                return {item["description"]["contract"]["name"]: item["request"] for item in entries}

            items = requests()
            first = items["composition.overview"]
            second = items["composition.brief"]
            sequence = [first, second, first]
            approved = self.approve_batch(client, sequence)
            pending, _ = self.reviewed_plan(client, sequence)
            review = self.query(client, approved + "/review", api.APPROVER)
            self.assertEqual([item["request"] for item in review["calls"]], sequence)
            self.assertEqual(len(review["permission_sets_by_run"]["run-01"]), 1)
            self.assertCountEqual(review["permission_sets_by_run"]["run-01"][0], both)
            folder = self.root / "a"
            hold = folder / "hold"
            hold.touch()
            client.request("POST", approved + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            try:
                deadline = time.monotonic() + 2
                while not (folder / "started").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                # The running action remains authorized. Only the second
                # composition loses its explicit prerequisite.
                policy["run-01"]["owner"] = ["progress", "read-counts"]
                access.write_text(json.dumps(policy))
            finally:
                hold.unlink()
            response = client.getresponse()
            self.assertEqual((response.status, response.read()), (409, b"stale_response"))
            self.assertEqual((folder / "started").read_text().splitlines(), ["invoked"])
            self.query(client, approved + "/execute", api.OWNER, 404, "POST")
            self.query(client, pending + "/review", api.APPROVER, 409)
            self.assertNotIn("composition.brief", requests())
            self.preflight(client, sequence, 403, api.OWNER)
            self.assertEqual((folder / "started").read_text().splitlines(), ["invoked"])
            fresh = self.approve_batch(client, [first])
            self.query(client, fresh + "/execute", api.OWNER, 200, "POST")
            self.assertEqual((folder / "started").read_text().splitlines(), ["invoked", "invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_disconnect_releases_batch_and_source(self):
        with self.batch_service() as (client, _, _, calls):
            first = self.approve_batch(client, calls)
            second = self.approve_batch(client, calls[1:])
            queued = self.approve_batch(client, calls[:1])
            folder = self.root / "a"
            watch = folder / "watch"
            os.mkfifo(watch)
            a, b = folder / "hold", self.root / "b/hold"
            workers = [self.client(f"{client.host}:{client.port}") for _ in range(2)]
            with os.fdopen(os.open(watch, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as reader:
                a.touch()
                b.touch()
                try:
                    for worker, plan in zip(workers, (first, second)):
                        worker.request("POST", plan + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
                    deadline = time.monotonic() + 2
                    while not (self.root / "b/started").exists() or reader.read(1) != b"1":
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.01)
                    self.query(client, queued + "/execute", api.OWNER, 429, "POST")
                    workers[0].close()
                    # EOF proves the first subprocess released its writer
                    # without being allowed to finish by the test.
                    while reader.read(1) != b"":
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.01)
                    watch.unlink()
                    a.unlink()
                    self.query(client, first + "/execute", api.OWNER, 404, "POST")
                    self.query(client, queued + "/execute", api.OWNER, 200, "POST")
                finally:
                    a.unlink(missing_ok=True)
                    b.unlink(missing_ok=True)
            response = workers[1].getresponse()
            self.assertEqual(response.status, 200, response.read())
            self.assertEqual((folder / "started").read_text().splitlines(), ["invoked", "invoked"])
            self.assertEqual((self.root / "b/started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_source_capacity_failure_consumes_only_started_plan(self):
        with self.batch_service() as (client, _, _, calls):
            busy = self.approve_batch(client, calls[1:])
            next_plan = self.approve_batch(client, calls[1:])
            folder = self.root / "a"
            hold, started = folder / "hold", folder / "started"
            workers = [self.client(f"{client.host}:{client.port}") for _ in range(4)]
            hold.touch()
            try:
                for worker in workers:
                    worker.request("GET", api.A, headers={"Authorization": f"Bearer {api.OWNER}"})
                deadline = time.monotonic() + 2
                while not started.exists() or len(started.read_text().splitlines()) < len(workers):
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                self.assertEqual(self.query(client, busy + "/execute", api.OWNER, 503, "POST"), b"busy")
                self.query(client, busy + "/execute", api.OWNER, 404, "POST")
                self.assertFalse((self.root / "b/started").exists())
                self.assertTrue(self.query(client, next_plan + "/status", api.OWNER)["approved"])
            finally:
                hold.unlink()
            for worker in workers:
                response = worker.getresponse()
                self.assertEqual(response.status, 200, response.read())
            self.query(client, next_plan + "/execute", api.OWNER, 200, "POST")
            self.assertEqual((self.root / "b/started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_revocation_between_directory_selection_and_source_dispatch(self):
        with self.batch_service() as (client, access, policy, calls):
            for path in (api.A, calls[0]["path"], "/compositions/overview/run-01",
                         "/research-queue-status/run-01", "/research-window/run-01/0"):
                with self.subTest(path=path):
                    access.unlink()
                    os.mkfifo(access)
                    client.request("GET", path, headers={"Authorization": f"Bearer {api.OWNER}"})
                    with self.policy_writer(access) as gate:
                        access.unlink()
                        access.write_text("{}")
                        gate.write(json.dumps(policy))
                    response = client.getresponse()
                    self.assertEqual((response.status, response.read()), (403, b"denied"))
                    self.assertFalse(list(self.root.glob("*/started")))
            access.write_text(json.dumps(policy))
            self.query(client, api.A, api.OWNER)
            self.assertEqual((self.root / "a/started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_dispatch_rechecks_other_runs_after_directory_selection(self):
        with self.batch_service() as (client, access, policy, calls):
            approved = self.approve_batch(client, calls)
            access.unlink()
            os.mkfifo(access)
            client.request("POST", approved + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            # First read validates the whole plan, second selects the
            # directory. Revoke the other run before opening the source.
            for step in ("batch", "directory"):
                with self.policy_writer(access) as gate:
                    access.unlink()
                    if step == "batch":
                        os.mkfifo(access)
                    else:
                        access.write_text(json.dumps({"run-01": policy["run-01"]}))
                    gate.write(json.dumps(policy))
            response = client.getresponse()
            self.assertEqual((response.status, response.read()), (409, b"stale_response"))
            self.assertFalse(list(self.root.glob("*/started")))
            access.write_text(json.dumps(policy))
            self.query(client, approved + "/execute", api.OWNER, 404, "POST")

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_discovery_uses_current_catalog_after_policy_read(self):
        config = self.root / "recipes.json"
        recipes = json.loads(Path("compositions.json").read_bytes())
        config.write_text(json.dumps(recipes))
        access = self.root / "access.json"
        policy = json.dumps({"run-01": dict(owner=True, viewer=True, generation=1)})
        access.write_text(policy)
        with api.service(self.root, access=access, compositions=config, reload=True, approval=True) as address:
            client = self.client(address)
            path = "/capabilities/all"
            original = self.query(client, path, api.PLANNER)
            access.unlink()
            os.mkfifo(access)
            delayed = self.client(address)
            delayed.request("GET", path, headers={"Authorization": f"Bearer {api.PLANNER}"})
            with self.policy_writer(access) as gate:
                access.unlink()
                access.write_text(policy)
                recipes[0]["label"] = "updated"
                temp = config.with_suffix(".tmp")
                temp.write_text(json.dumps(recipes))
                temp.replace(config)
                deadline = time.monotonic() + 2
                while True:
                    current = self.query(client, path, api.PLANNER)
                    if current["compositions"]["overview"]["label"] == "updated":
                        break
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                gate.write(policy)
            response = delayed.getresponse()
            body = response.read()
            self.assertEqual(response.status, 200, body)
            self.assertEqual(json.loads(body), current)
            self.assertEqual(current["runs"], ["run-01"])
            self.assertNotEqual(original["compositions"]["overview"]["revision"],
                                current["compositions"]["overview"]["revision"])
            old = next(item["request"] for item in original["contracts_by_run"]["run-01"]
                       if item.get("composition", {}).get("id") == "overview")
            self.preflight(client, [old], 409, api.PLANNER)

    def policy_writer(self, access):
        deadline = time.monotonic() + 2
        while True:
            try:
                writer = os.open(access, os.O_WRONLY | os.O_NONBLOCK)
                return os.fdopen(writer, "w")
            except OSError as error:
                if error.errno != errno.ENXIO or time.monotonic() >= deadline:
                    raise
                time.sleep(0.01)

    def batch_binary(self):
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo invoked >> "$1/started"
if [ -p "$1/watch" ]; then exec 3>"$1/watch"; printf 1 >&3; fi
while [ -f "$1/hold" ]; do sleep 0.02; done
if [ -f "$1/fail" ]; then exit 1; fi
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        return binary

    @contextmanager
    def batch_service(self):
        self.register()
        binary = self.batch_binary()
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=False, generation=1)
        policy = {"run-01": grant, "run-02": grant}
        access.write_text(json.dumps(policy))
        with api.service(self.root, binary, access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]
            calls = [next(i["request"] for i in catalog[run]
                          if i["description"]["contract"]["name"] == "progress.summary")
                     for run in policy]
            yield client, access, policy, calls

    def reviewed_plan(self, client, calls):
        receipt = self.preflight(client, calls, token=api.OWNER, path="/plans/prepare")
        base = "/plans/" + receipt["id"]
        review = self.query(client, base + "/review", api.APPROVER)
        return base, {"Authorization": f"Bearer {api.APPROVER}", "X-Nexus-Confirmation": review["confirmation"]}

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_generation_rollback_blocks_batch_before_first_source(self):
        with self.batch_service() as (client, access, policy, calls):
            pending, _ = self.reviewed_plan(client, calls)
            approved = self.approve_batch(client, calls)
            access.write_text(json.dumps({**policy, "run-02": dict(policy["run-02"], generation=2)}))
            self.query(client, api.B, api.OWNER)
            access.write_text(json.dumps(policy))

            # The saved grant matches again, but a successful read already
            # bound run-02 to a newer generation in this process.
            self.query(client, api.B, api.OWNER, 409)
            self.query(client, approved + "/execute", api.OWNER, 409, "POST")
            self.assertFalse((self.root / "a/started").exists())
            self.assertEqual((self.root / "b/started").read_text().splitlines(), ["invoked"])
            self.assertEqual(self.query(client, "/plans/pending", api.APPROVER)["pending"], [])
            self.query(client, pending + "/review", api.APPROVER, 409)
            self.query(client, pending + "/review", api.APPROVER, 404)
            for path in ("/capabilities", "/capabilities/advanced", "/capabilities/all"):
                catalog = self.query(client, path, api.OWNER)
                self.assertEqual(catalog["runs"], ["run-01"])
                self.assertNotIn("run-02", catalog["generation_by_run"])
                self.assertNotIn("run-02", catalog["contracts_by_run"])
            for path in ("/plans/validate", "/plans/prepare"):
                self.preflight(client, calls, 409, api.OWNER, path)
            self.preflight(client, calls[:1], token=api.OWNER)
            access.write_text(json.dumps({**policy, "run-02": dict(policy["run-02"], generation=3)}))
            restored = self.query(client, "/capabilities/all", api.OWNER)
            self.assertEqual(restored["generation_by_run"]["run-02"], "3")
            self.assertEqual(self.query(client, api.B, api.OWNER)["generation"], "3")

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_known_directory_conflicts_exclude_pending_batches(self):
        with self.batch_service() as (client, access, policy, calls):
            copy = shutil.copytree(self.root / "b", self.root / "copy")
            alternate = [
                dict(policy["run-02"], directory=str(copy.resolve())),
                dict(policy["run-02"], directory_id=api.directory_id(copy)),
            ]
            plans = []
            # Preparing a plan must not itself establish a directory binding.
            for grant in alternate:
                access.write_text(json.dumps({**policy, "run-02": grant}))
                pending, _ = self.reviewed_plan(client, calls)
                plans.append((pending, self.approve_batch(client, calls)))
            access.write_text(json.dumps(policy))
            self.query(client, api.B, api.OWNER)
            for grant, (pending, approved) in zip(alternate, plans):
                with self.subTest(field=set(grant) - set(policy["run-02"])):
                    access.write_text(json.dumps({**policy, "run-02": grant}))
                    self.query(client, approved + "/execute", api.OWNER, 409, "POST")
                    self.assertFalse((self.root / "a/started").exists())
                    self.assertEqual(self.query(client, "/plans/pending", api.APPROVER)["pending"], [])
                    self.query(client, pending + "/review", api.APPROVER, 409)
                    self.preflight(client, calls, 409, api.OWNER)
                    catalog = self.query(client, "/capabilities/all", api.OWNER)
                    self.assertEqual(catalog["runs"], ["run-01"])
            self.assertFalse((copy / "started").exists())
            grant = dict(alternate[0], directory_id=api.directory_id(copy), generation=2)
            access.write_text(json.dumps({**policy, "run-02": grant}))
            catalog = self.query(client, "/capabilities/all", api.OWNER)
            self.assertEqual(catalog["generation_by_run"]["run-02"], "2")
            self.query(client, api.B, api.OWNER)
            self.assertEqual((copy / "started").read_text().splitlines(), ["invoked"])

    def approve_batch(self, client, calls):
        base, headers = self.reviewed_plan(client, calls)
        client.request("POST", base + "/approve", headers=headers)
        response = client.getresponse()
        self.assertEqual(response.status, 200, response.read())
        return base

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_marker_must_be_bounded_regular_file(self):
        with self.batch_service() as (client, _, _, calls):
            marker = self.root / "a/.nexus-source"
            marker.write_bytes(b"alpha".ljust(65537))
            self.assertEqual(self.query(client, api.A, api.OWNER, 502), b"output_limit")
            marker.write_bytes(b"alpha\xff")
            self.assertEqual(self.query(client, api.A, api.OWNER, 503), b"source_unavailable")
            marker.unlink()
            os.mkfifo(marker)
            base = self.approve_batch(client, calls)
            self.assertEqual(self.query(client, base + "/execute", api.OWNER, 503, "POST"), b"source_unavailable")
            self.assertFalse(list(self.root.glob("*/started")))
            marker.unlink()
            marker.write_bytes(b"alpha".ljust(65536))
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
            self.query(client, api.A, api.OWNER)
            self.assertEqual((self.root / "a/started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_marker_replaced_during_batch(self):
        with self.batch_service() as (client, _, _, calls):
            base = self.approve_batch(client, calls)
            folder = self.root / "a"
            marker = folder / ".nexus-source"
            gate = folder / "hold"
            gate.touch()
            client.request("POST", base + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            deadline = time.monotonic() + 2
            try:
                while not (folder / "started").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                marker.unlink()
                os.mkfifo(marker)
            finally:
                gate.unlink()
            response = client.getresponse()
            self.assertEqual((response.status, response.read()), (503, b"source_unavailable"))
            self.assertFalse((self.root / "b/started").exists())
            self.assertEqual((folder / "started").read_text().splitlines(), ["invoked"])
            marker.unlink()
            marker.write_text("alpha")
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
            self.query(client, api.A, api.OWNER)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_concurrent_execution_consumes_once(self):
        with self.batch_service() as (client, _, _, calls):
            base = self.approve_batch(client, calls)
            # Send both requests before collecting either response. The
            # winner can be either connection, but each item runs once.
            other = self.client(f"{client.host}:{client.port}")
            for worker in (client, other):
                worker.request("POST", base + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            responses = {}
            for worker in (client, other):
                response = worker.getresponse()
                responses[response.status] = response.read()
            self.assertEqual(set(responses), {200, 404})
            self.assertEqual(responses[404], b"unknown_plan")
            receipt = json.loads(responses[200])
            self.assertEqual("/plans/" + receipt["plan_id"], base)
            self.assertEqual([item["request"] for item in receipt["results"]], calls)
            for folder in ("a", "b"):
                self.assertEqual((self.root / folder / "started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_execution_capacity_does_not_mask_consumption(self):
        with self.batch_service() as (client, _, _, calls):
            first, second, queued = [self.approve_batch(client, [call]) for call in (*calls, calls[0])]
            waiting, _ = self.reviewed_plan(client, calls)
            gates = [self.root / folder / "hold" for folder in ("a", "b")]
            for gate in gates:
                gate.touch()
            workers = [self.client(f"{client.host}:{client.port}") for _ in gates]
            try:
                for worker, plan in zip(workers, (first, second)):
                    worker.request("POST", plan + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
                deadline = time.monotonic() + 2
                while not all(gate.with_name("started").exists() for gate in gates):
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                self.query(client, first + "/execute", api.OWNER, 404, "POST")
                self.query(client, queued + "/execute", api.VIEWER, 404, "POST")
                self.query(client, waiting + "/execute", api.OWNER, 403, "POST")
                self.assertEqual(self.query(client, queued + "/execute", api.OWNER, 429, "POST"), b"plans_busy")
                self.assertTrue(self.query(client, queued + "/status", api.OWNER)["approved"])
            finally:
                for gate in gates:
                    gate.unlink()
            for worker in workers:
                response = worker.getresponse()
                self.assertEqual(response.status, 200, response.read())
            self.query(client, queued + "/execute", api.OWNER, 200, "POST")
            self.query(client, queued + "/execute", api.OWNER, 404, "POST")
            self.assertEqual([gate.with_name("started").read_text().splitlines() for gate in gates],
                             [["invoked", "invoked"], ["invoked"]])

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_middle_runtime_timeout_consumes_only_its_batch(self):
        with self.batch_service() as (client, _, _, calls):
            base = self.approve_batch(client, [*calls, calls[0]])
            independent = self.approve_batch(client, [calls[1]])
            hold = self.root / "b/hold"
            hold.touch()
            # The second command exceeds its own limit, before the batch deadline.
            client.close()
            client.timeout = 10
            try:
                body = self.query(client, base + "/execute", api.OWNER, 504, "POST")
                self.assertEqual(body, b"runtime_timeout")
            finally:
                hold.unlink()
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
            for folder in ("a", "b"):
                self.assertEqual((self.root / folder / "started").read_text().splitlines(), ["invoked"])
            results = self.query(client, independent + "/execute", api.OWNER, 200, "POST")["results"]
            self.assertEqual([r["request"] for r in results], [calls[1]])
            self.assertEqual((self.root / "b/started").read_text().splitlines(), ["invoked", "invoked"])

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_failed_batch_is_not_replayed(self):
        with self.batch_service() as (client, _, _, calls):
            base = self.approve_batch(client, [*calls, calls[0]])
            failure = self.root / "b/fail"
            failure.touch()
            self.assertEqual(self.query(client, base + "/execute", api.OWNER, 502, "POST"), b"runtime_failed")
            failure.unlink()
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
            for folder in ("a", "b"):
                self.assertEqual((self.root / folder / "started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_policy_timeout_before_dispatch(self):
        with self.batch_service() as (client, access, policy, calls):
            base = self.approve_batch(client, calls)
            waiting, confirm = self.reviewed_plan(client, calls)
            access.unlink()
            os.mkfifo(access)
            with os.fdopen(os.open(access, os.O_RDWR | os.O_NONBLOCK), "wb"):
                for path in ("/plans/validate", "/plans/prepare"):
                    self.preflight(client, calls, 503, api.OWNER, path)
                client.request("POST", waiting + "/approve", headers=confirm)
                response = client.getresponse()
                self.assertEqual(response.status, 503, response.read())
                self.query(client, base + "/execute", api.OWNER, 503, "POST")
            access.unlink()
            access.write_text(json.dumps(policy))
            self.query(client, base + "/execute", api.OWNER, 404, "POST")
            self.assertFalse(self.query(client, waiting + "/review", api.APPROVER)["approved"])
            pending = self.query(client, "/plans/pending", api.APPROVER)["pending"]
            self.assertEqual(["/plans/" + row["id"] for row in pending], [waiting])
            self.assertFalse(list(self.root.glob("*/started")))

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_revoke_other_run_before_dispatch(self):
        with self.batch_service() as (client, access, policy, calls):
            base = self.approve_batch(client, calls)
            access.unlink()
            os.mkfifo(access)
            client.request("POST", base + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            # Supply a valid snapshot for the batch check, then revoke the
            # second run before the first invocation obtains its policy.
            with self.policy_writer(access) as gate:
                access.unlink()
                access.write_text(json.dumps({"run-01": policy["run-01"]}))
                gate.write(json.dumps(policy))
            response = client.getresponse()
            body = response.read()
            self.assertFalse(list(self.root.glob("*/started")))
            self.assertEqual((response.status, body), (409, b"stale_response"))
            self.query(client, base + "/execute", api.OWNER, 404, "POST")

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_revoke_earlier_batch_item(self):
        self.check_changed_batch(None, 403, b"unavailable_call")

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_retarget_earlier_batch_item(self):
        self.check_changed_batch(dict(generation=1, owner=True, viewer=False,
                                      directory=str((self.root / "b").resolve())), 409, b"stale_response")

    def check_changed_batch(self, replacement, expected, error):
        self.register()
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo invoked >> "$1/started"
while [ ! -f "$1/release" ]; do sleep 0.02; done
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        (self.root / "a/release").touch()
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=False, generation=1)
        access.write_text(json.dumps({"run-01": grant, "run-02": grant}))
        with api.service(self.root, binary, access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", api.OWNER)["contracts_by_run"]
            calls = [next(i["request"] for i in catalog[run]
                          if i["description"]["contract"]["name"] == "progress.summary")
                     for run in ("run-01", "run-02", "run-02")]
            receipt = self.preflight(client, calls, token=api.OWNER, path="/plans/prepare")
            base = "/plans/" + receipt["id"]
            review = self.query(client, base + "/review", api.APPROVER)
            self.assertEqual(set(review["permission_sets_by_run"]), {"run-01", "run-02"})
            for choices in review["permission_sets_by_run"].values():
                self.assertCountEqual(choices, [["progress", "research-status"], ["progress", "read-counts"]])
            client.request("POST", base + "/approve", headers={
                "Authorization": f"Bearer {api.APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
            response = client.getresponse()
            self.assertEqual(response.status, 200, response.read())
            self.assertFalse((self.root / "a/started").exists())
            pending = self.client(address)
            pending.request("POST", base + "/execute", headers={"Authorization": f"Bearer {api.OWNER}"})
            deadline = time.monotonic() + 2
            try:
                while not (self.root / "b/started").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                self.assertTrue((self.root / "a/started").exists())
                self.query(client, base + "/execute", api.OWNER, 404, "POST")
                rules = {"run-02": grant}
                if replacement:
                    rules["run-01"] = replacement
                access.write_text(json.dumps(rules))
            finally:
                (self.root / "b/release").touch()
            response = pending.getresponse()
            self.assertEqual(response.status, expected)
            self.assertEqual(response.read(), error)
            self.assertEqual((self.root / "b/started").read_text().splitlines(), ["invoked"])

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_late_response(self):
        self.register()
        access = self.root / "access.json"
        binary = self.root / "stub"
        folder = self.root / "a"
        binary.write_text("""#!/bin/sh
touch "$1/started"
while [ ! -f "$1/release" ]; do sleep 0.02; done
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)

        def allow(generation):
            grant = dict(owner=True, viewer=True, generation=generation)
            access.write_text(json.dumps({"run-01": grant}))

        allow(1)
        with api.service(self.root, binary, access) as address:
            client = self.client(address)
            path = "/progress/run-01"
            client.request("GET", path, headers={"Authorization": f"Bearer {api.VIEWER}"})
            deadline = time.monotonic() + 2
            while not (folder / "started").exists():
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.01)
            allow(2)
            (folder / "release").touch()
            response = client.getresponse()
            self.assertEqual(response.status, 409)
            self.assertEqual(response.read(), b"stale_response")
            self.query(client, path, api.VIEWER)
            binary.unlink()
            self.query(client, path, api.VIEWER, 503)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_revoke_only_progress_during_read(self):
        self.register()
        access = self.root / "access.json"
        rule = dict(owner=True, viewer=["research-status", "progress"], generation=1)
        access.write_text(json.dumps({"run-01": rule}))
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo '{"run-01":{"owner":true,"viewer":["research-status"],"generation":2}}' > "$1/../access.json"
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        with api.service(self.root, binary, access) as address:
            client = self.client(address)
            self.assertEqual(self.query(client, "/progress/run-01", api.VIEWER, 403), b"denied")
            raw = self.query(client, api.A, api.VIEWER)
            self.assertEqual(raw["actions"], ["research-status"])
            self.assertEqual(raw["status"]["completed"], 3)

    @unittest.skipUnless(RUNTIME and GRID, "set WEX_RUNTIME and WEX_GRID")
    def test_live_action_scope(self):
        sp, grid = self.prepare()
        sp("a", "research-create", "layout", data=grid)
        sp("a", "research-queue-create", "demo", data=b'{"plans":["layout"],"budget":4}')
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=["research-window", "research-queue-status"], generation=1)
        access.write_text(json.dumps({"run-01": grant}))
        queue = "/research-queue-status/run-01"
        window = "/research-window/run-01/0"
        with api.service(self.root, RUNTIME, access) as address:
            client = self.client(address)
            self.query(client, queue, api.OWNER)
            self.query(client, queue, api.VIEWER, 403)
            self.query(client, api.A, api.VIEWER, 403)
            self.query(client, window, api.VIEWER)
            grant.update(generation=2, viewer=["research-status", "research-queue-status"])
            access.write_text(json.dumps({"run-01": grant}))
            self.query(client, queue, api.VIEWER)
            self.query(client, window, api.VIEWER, 403)
            self.query(client, "/progress/run-01", api.VIEWER, 403)

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_source_and_access_changes_during_query(self):
        self.register()
        access = self.root / "access.json"
        marker = self.root / "a/.nexus-source"
        grant = dict(owner=True, viewer=True, generation=1)
        access.write_text(json.dumps({"run-01": grant}))
        binary = self.root / "stub"
        binary.write_text("""#!/bin/sh
echo beta > "$1/.nexus-source"
echo '{"id":"layout","completed":3,"failed":0,"interrupted":0,"submitted":3,"total":4,"finished":false}'
""")
        binary.chmod(0o700)
        with api.service(self.root, binary, access) as address:
            client = self.client(address)
            headers = {"Authorization": "Bearer " + api.VIEWER, "X-Nexus-Generation": "0"}
            client.request("GET", api.A, headers=headers)
            response = client.getresponse()
            self.assertEqual(response.status, 409)
            self.assertEqual(response.read(), b"stale_response")
            self.assertEqual(marker.read_text(), "alpha")
            self.assertEqual(self.query(client, api.A, api.VIEWER, 409), b"verify_identity")
            marker.write_text("alpha")
            binary.write_text('#!/bin/sh\necho "{}" > "$1/../access.json"\nexit 7\n')
            self.assertEqual(self.query(client, api.A, api.VIEWER, 403), b"denied")

    @unittest.skipUnless(os.name == "posix", "POSIX executable stub")
    def test_process_errors(self):
        self.register()
        binary = self.root / "stub"
        with api.service(self.root, binary) as address:
            client = self.client(address)
            self.query(client, api.A, api.OWNER, 503)
            for code, status, error in [
                ("exit 7", 502, b"runtime_failed"),
                ("echo '{}'", 502, b"invalid_status"),
                ("head -c 65537 /dev/zero", 502, b"output_limit"),
                ("exec sleep 9", 504, b"runtime_timeout"),
            ]:
                binary.write_text("#!/bin/sh\n" + code + "\n")
                binary.chmod(0o700)
                client.timeout = 8
                client.close()
                self.assertEqual(self.query(client, api.A, api.OWNER, status), error)
            (self.root / "a/.nexus-source").write_text("beta")
            self.query(client, api.A, api.OWNER, 409)


if __name__ == "__main__":
    unittest.main()
