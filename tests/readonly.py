"""Run after cargo build, from the repository root."""
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
import time
import unittest

PLANNER = secrets.token_hex(24)
APPROVER = secrets.token_hex(24)
OWNER, VIEWER = secrets.token_hex(24), secrets.token_hex(24)
A, B = "/research-status/run-01", "/research-status/run-02"
BINARY = Path("target/debug/wex-nexus" + (".exe" if os.name == "nt" else ""))


def directory_id(path):
    return subprocess.check_output([BINARY, "--directory-id", path], text=True, timeout=5).strip()


@contextmanager
def service(root, runtime=None, access=None, compositions=None, runs=None, reload=False, providers=None, approval=False, primary=None):
    env = dict(os.environ, NEXUS_OWNER=OWNER, NEXUS_VIEWER=VIEWER, NEXUS_FIXTURES=str(root))
    env.pop("NEXUS_SP_BIN", None)
    env.pop("NEXUS_ACCESS", None)
    env.pop("NEXUS_COMPOSITIONS", None)
    env.pop("NEXUS_RUNS", None)
    env.pop("NEXUS_RELOAD_COMPOSITIONS", None)
    env.pop("NEXUS_ENABLED_PROVIDERS", None)
    env.pop("NEXUS_APPROVER", None)
    env.pop("NEXUS_PLANNER", None)
    if approval:
        env["NEXUS_PLANNER"] = PLANNER
        env["NEXUS_APPROVER"] = APPROVER
    env.pop("NEXUS_PRIMARY_ENABLED", None)
    if primary:
        env["NEXUS_PRIMARY_ENABLED"] = str(primary)
    if providers:
        env["NEXUS_ENABLED_PROVIDERS"] = str(providers)
    if reload:
        env["NEXUS_RELOAD_COMPOSITIONS"] = "1"
    if runs:
        env["NEXUS_RUNS"] = str(runs)
    if compositions:
        env["NEXUS_COMPOSITIONS"] = str(compositions)
    if access:
        env["NEXUS_ACCESS"] = str(access)
    if runtime:
        env["NEXUS_SP_BIN"] = str(runtime)
    with subprocess.Popen(
        [BINARY], stdout=subprocess.PIPE, text=True,
        env=env,
    ) as process:
        try:
            address = process.stdout.readline().strip()
            if not address.startswith("http://127.0.0.1:"):
                raise RuntimeError("expected loopback listener")
            yield address.removeprefix("http://")
        finally:
            process.terminate()
            process.wait(timeout=5)


class ReadOnly(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = shutil.copytree(Path("fixtures"), Path(temp.name) / "data")

    def client(self, address):
        client = HTTPConnection(address, timeout=3)
        self.addCleanup(client.close)
        return client

    def query(self, client, path, token, expected=200, method="GET"):
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        client.request(method, path, headers=headers)
        response = client.getresponse()
        body = response.read()
        self.assertEqual(response.status, expected, body)
        if expected == 200:
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            return json.loads(body)
        self.assertNotIn(str(self.root).encode(), body)
        return body

    def test_service_diagnostics_are_owner_only(self):
        path = "/runtime/services"
        with service(self.root) as address:
            client = self.client(address)
            self.query(client, path, None, 401)
            self.query(client, path, VIEWER, 403)
            self.query(client, path + "?detail=true", OWNER, 400)
            self.query(client, path, OWNER, 405, method="POST")
            ready = dict(state="ready", needs=[], missing=[])
            self.assertEqual(self.query(client, path, OWNER), {
                "composition_reload": "disabled",
                "provider_reload": "disabled", "primary_enabled": True, "primary_reload": "disabled",
                "services": {"runs": ready, "recipes": ready, "provider/fixture": ready,
                             "workspace": dict(ready, needs=["runs", "recipes"])},
            })

    def test_plan_tracks_only_selected_recipes(self):
        config = self.root / "recipes.json"
        recipes = json.loads(Path("compositions.json").read_bytes())
        config.write_text(json.dumps(recipes))
        with service(self.root, approval=True, compositions=config, reload=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]["run-01"]
            requests = {i["description"]["contract"]["name"]: i["request"] for i in catalog}

            def approved(*names):
                calls = [requests[name] for name in names]
                plan = self.preflight(client, calls, token=PLANNER, path="/plans/prepare")
                base = "/plans/" + plan["id"]
                review = self.query(client, base + "/review", APPROVER)
                client.request("POST", base + "/approve", headers={
                    "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
                response = client.getresponse()
                self.assertEqual(response.status, 200, response.read())
                return base + "/execute"

            plain = approved("progress.counts")
            mixed = approved("progress.summary", "composition.overview")
            stale = approved("progress.summary", "composition.brief")
            for present in (False, True):
                config.write_text(json.dumps([r for r in recipes if present or r["id"] != "brief"]))
                deadline = time.monotonic() + 4
                while ("brief" in self.query(client, "/capabilities", PLANNER)["compositions"]) != present:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.04)
            self.query(client, stale, PLANNER, 409, "POST")
            self.assertEqual(len(self.query(client, plain, PLANNER, 200, "POST")["results"]), 1)
            results = self.query(client, mixed, PLANNER, 200, "POST")["results"]
            self.assertEqual(results[1]["composition"]["id"], "overview")

    def test_plan_capacity_after_recipe_reload(self):
        config = self.root / "recipes.json"
        recipes = json.loads(Path("compositions.json").read_bytes())
        config.write_text(json.dumps(recipes))
        with service(self.root, approval=True, compositions=config, reload=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)
            batch = catalog["invocation"]["batch"]
            requests = {i["description"]["contract"]["name"]: i["request"]
                        for i in catalog["contracts_by_run"]["run-01"]}
            def prepare(name, expected=200):
                return self.preflight(client, [requests[name]], expected, PLANNER, batch["prepare"]["path"])
            def status(plan, expected=200):
                return self.query(client, batch["status"]["path"].format(id=plan["id"]), PLANNER, expected)

            valid = prepare("progress.summary")
            for _ in range(batch["max_pending"] - 2):
                prepare("composition.overview")
            obsolete = prepare("composition.brief")
            prepare("progress.summary", 429)
            config.write_text(json.dumps([r for r in recipes if r["id"] != "brief"]))
            deadline = time.monotonic() + 4
            while "brief" in self.query(client, "/capabilities", PLANNER)["compositions"]:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.04)
            replacement = prepare("progress.summary")
            prepare("progress.summary", 429)
            status(obsolete, 404)
            for plan in (valid, replacement):
                self.assertFalse(status(plan)["approved"])

    def test_capacity_recovery_is_scoped_to_caller(self):
        access = self.root / "access.json"
        def configure(generation):
            access.write_text(json.dumps({"run-01": dict(generation=generation, owner=True, viewer=True)}))
        configure(1)
        with service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            def discover():
                catalog = self.query(client, "/capabilities", PLANNER)
                return catalog["invocation"]["batch"], catalog["contracts_by_run"]["run-01"][0]["request"]
            batch, request = discover()
            def prepare(token, expected=200):
                return self.preflight(client, [request], expected, token, batch["prepare"]["path"])
            viewer = prepare(VIEWER)
            for _ in range(batch["max_pending"]):
                old = prepare(PLANNER)
            access.write_text("{")
            prepare(PLANNER, 503)
            configure(1)
            prepare(PLANNER, 429)
            configure(2)
            batch, request = discover()
            prepare(PLANNER)
            self.query(client, batch["status"]["path"].format(id=old["id"]), PLANNER, 404)
            self.query(client, batch["status"]["path"].format(id=viewer["id"]), VIEWER, 409)

    def test_invalid_access_directory_never_falls_back_to_default(self):
        access = self.root / "access.json"
        rule = dict(owner=True, viewer=True, generation=1)
        access.write_text(json.dumps({"run-01": rule}))
        with service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
            calls = [catalog["run-01"][0]["request"]]
            receipt = self.preflight(client, calls, token=PLANNER, path="/plans/prepare")
            base = "/plans/" + receipt["id"]
            original = self.query(client, base + "/review", APPROVER)
            for value in (None, "", "relative", str(self.root.resolve()) + "\x00suffix"):
                with self.subTest(directory=value):
                    access.write_text(json.dumps({"run-01": dict(rule, directory=value)}))
                    for path, token in [(A, VIEWER), ("/capabilities/all", PLANNER),
                                        (base + "/review", APPROVER), ("/plans/pending", APPROVER)]:
                        self.assertEqual(self.query(client, path, token, 503), b"access_unavailable")
                    for path in ("/plans/validate", "/plans/prepare"):
                        self.preflight(client, calls, 503, PLANNER, path)
            access.write_text(json.dumps({"run-01": rule}))
            restored = self.query(client, base + "/review", APPROVER)
            self.assertEqual(restored["confirmation"], original["confirmation"])
            self.assertFalse(restored["approved"])
            self.query(client, A, VIEWER)
            access.write_text(json.dumps({"run-01": dict(rule, directory=str((self.root / "a").resolve()))}))
            self.query(client, A, VIEWER)

    def test_access_byte_limit(self):
        access = self.root / "access.json"
        policy = json.dumps({"run-01": dict(owner=True, viewer=True, generation=1)})
        access.write_bytes(policy.encode().ljust(1024 * 1024))
        with service(self.root, access=access) as address:
            client = self.client(address)
            self.query(client, A, VIEWER)
            with access.open("ab") as stream:
                stream.write(b" ")
            self.assertEqual(self.query(client, A, VIEWER, 503), b"access_unavailable")
            self.query(client, "/capabilities/all", OWNER, 503)
            access.write_text(policy)
            self.query(client, A, VIEWER)

    def test_plan_requires_one_json_content_type(self):
        with service(self.root, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
            body = json.dumps({"calls": [catalog["run-01"][0]["request"]]}).encode()

            def post(path, types):
                client.putrequest("POST", path)
                client.putheader("Authorization", f"Bearer {PLANNER}")
                for value in types:
                    client.putheader("Content-Type", value)
                client.putheader("Content-Length", str(len(body)))
                client.endheaders(body)
                response = client.getresponse()
                return response.status, response.read()

            for path in ("/plans/prepare", "/plans/validate"):
                for types in ([], ["application/json", "text/plain"], ["text/plain", "application/json"],
                              ["application/json"] * 2, ["application/json; charset=utf-8, text/plain"]):
                    with self.subTest(path=path, types=types):
                        self.assertEqual(post(path, types), (415, b"expected_json"))
            self.assertEqual(self.query(client, "/plans/pending", APPROVER)["pending"], [])
            for path in ("/plans/validate", "/plans/prepare"):
                self.assertEqual(post(path, ['Application/JSON; charset="utf-8"'])[0], 200)
            self.assertEqual(len(self.query(client, "/plans/pending", APPROVER)["pending"]), 1)

    def test_early_plan_rejection_signals_connection_close(self):
        with service(self.root, approval=True) as address:
            client = self.client(address)
            for path, auth, content_type, expected in (
                ("/plans/validate", "invalid", "application/json", 401),
                ("/plans/prepare", PLANNER, "text/plain", 415),
                ("/plans/unused/approve", APPROVER, "application/json", 403),
            ):
                with self.subTest(path=path):
                    # The client has sent the headers only. An early error
                    # must tell it to reconnect before sending another request.
                    client.putrequest("POST", path)
                    client.putheader("Authorization", f"Bearer {auth}")
                    client.putheader("Content-Type", content_type)
                    client.putheader("Content-Length", "10")
                    client.endheaders()
                    response = client.getresponse()
                    self.assertEqual(response.status, expected, response.read())
                    self.assertTrue(response.will_close)
                    catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
                    connection = client.sock
                    self.assertIsNotNone(connection)
                    self.preflight(client, [catalog["run-01"][0]["request"]], token=PLANNER)
                    self.assertIs(client.sock, connection)

    def test_incomplete_plan_bodies_preserve_state(self):
        with service(self.root, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
            calls = [catalog["run-01"][0]["request"]]

            def prepare():
                receipt = self.preflight(client, calls, token=PLANNER, path="/plans/prepare")
                base = "/plans/" + receipt["id"]
                review = self.query(client, base + "/review", APPROVER)
                return base, {"Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]}

            waiting, confirm = prepare()
            approved, headers = prepare()
            client.request("POST", approved + "/approve", headers=headers)
            response = client.getresponse()
            self.assertEqual(response.status, 200, response.read())

            # Leave each upload unfinished, including the terminating chunk
            # of otherwise empty action requests. No state change may occur.
            caller = {"Authorization": f"Bearer {PLANNER}"}
            proposal = {**caller, "Content-Type": "application/json"}
            requests = [
                ("/plans/validate", proposal, b"1\r\n{\r\n"),
                ("/plans/prepare", proposal, b"1\r\n{\r\n"),
                (waiting + "/approve", confirm, b""),
                (waiting + "/reject", {"Authorization": f"Bearer {APPROVER}"}, b""),
                (approved + "/cancel", caller, b""),
                (approved + "/execute", caller, b""),
            ]
            readers = []
            for path, auth, fragment in requests:
                reader = self.client(address)
                reader.request("POST", path, fragment, {**auth, "Transfer-Encoding": "chunked"})
                readers.append(reader)
            for reader in readers:
                response = reader.getresponse()
                self.assertEqual((response.status, response.read()), (408, b"plan_body_timeout"))
                self.assertTrue(response.will_close)
                reader.close()
            queue = self.query(client, "/plans/pending", APPROVER)["pending"]
            self.assertEqual(["/plans/" + item["id"] for item in queue], [waiting])
            self.assertFalse(self.query(client, waiting + "/status", PLANNER)["approved"])
            self.assertTrue(self.query(client, approved + "/status", PLANNER)["approved"])
            self.query(client, approved + "/execute", PLANNER, 200, "POST")

    def test_pending_plans(self):
        path = "/plans/pending"
        with service(self.root) as address:
            self.query(self.client(address), path, APPROVER, 404)
        with service(self.root, approval=True) as address:
            client = self.client(address)
            def pending():
                return self.query(client, path, APPROVER)["pending"]

            self.assertEqual(pending(), [])
            call = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]["run-01"][0]["request"]
            ids = [self.preflight(client, [call] * n, token=token, path="/plans/prepare")["id"]
                   for n, token in enumerate((PLANNER, VIEWER, OWNER), 1)]
            for token in (None, OWNER, VIEWER, PLANNER):
                self.query(client, path, token, 401)
            self.query(client, path + "?caller=owner", APPROVER, 400)
            rows = pending()
            for row in rows:
                self.assertTrue(0 <= row.pop("expires_in_seconds") <= 300)
            self.assertEqual(rows, [dict(id=key, caller=role, call_count=i)
                                   for i, (key, role) in enumerate(zip(ids, ("planner", "viewer", "owner")), 1)])
            base = "/plans/" + ids[0]
            review = self.query(client, base + "/review", APPROVER)
            client.request("POST", base + "/approve", headers={
                "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
            response = client.getresponse()
            self.assertEqual(response.status, 200, response.read())
            self.assertEqual([row["id"] for row in pending()], ids[1:])
            self.query(client, "/plans/" + ids[1] + "/cancel", VIEWER, 200, "POST")
            self.query(client, "/plans/" + ids[2] + "/reject", APPROVER, 200, "POST")
            self.assertEqual(pending(), [])
            self.query(client, base + "/execute", PLANNER, 200, "POST")

    def test_compute_failover(self):
        config = self.root / "primary.json"
        config.write_text("true")
        with service(self.root, approval=True, primary=config) as address:
            client = self.client(address)
            def switch(raw, enabled, health="healthy"):
                config.write_text(raw)
                deadline = time.monotonic() + 4
                while True:
                    report = self.query(client, "/runtime/services", OWNER)
                    if (report["primary_enabled"], report["primary_reload"]) == (enabled, health):
                        return
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.04)

            def snapshot():
                items = self.query(client, "/capabilities/advanced", VIEWER)["contracts_by_run"]["run-01"]
                calls = [item["request"] for item in items]
                self.assertEqual(len(calls), 2)
                catalog = self.query(client, "/capabilities/all", VIEWER)["contracts_by_run"]["run-01"]
                items.extend(item for item in catalog if "composition" in item)
                calls = [item["request"] for item in items]
                self.assertGreater(len(calls), 2)
                self.assertEqual(self.preflight(client, calls)["calls"], items)
                results = []
                for call in calls:
                    value = self.query(client, call["path"], VIEWER)
                    self.assertEqual(value.pop("request"), call)
                    value["status"].pop("read_at_ms")
                    results.append(value)
                    self.query(client, call["path"].replace("run-01", "run-02"), VIEWER, 403)
                return calls, results

            calls, expected = snapshot()
            waiting = self.preflight(client, calls, path="/plans/prepare")["id"]
            receipt = self.preflight(client, calls[2:], path="/plans/prepare")
            base = "/plans/" + receipt["id"]
            review = self.query(client, base + "/review", APPROVER)
            client.request("POST", base + "/approve", headers={
                "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
            response = client.getresponse()
            self.assertEqual(response.status, 200, response.read())
            switch("false", False)
            fallback, results = snapshot()
            fresh = self.preflight(client, fallback, path="/plans/prepare")["id"]
            def queued():
                return [p["id"] for p in self.query(client, "/plans/pending", APPROVER)["pending"]]
            self.assertEqual(queued(), [fresh])
            self.query(client, "/plans/" + waiting + "/review", APPROVER, 409)
            self.assertEqual(results, expected)
            self.assertNotEqual(fallback, calls)
            self.preflight(client, calls, 409)
            switch("{}", False, "rejected")
            self.assertEqual(snapshot(), (fallback, expected))
            switch("true", True)
            self.assertEqual(queued(), [])
            self.query(client, base + "/execute", VIEWER, 409, "POST")
            restored, results = snapshot()
            self.assertEqual(results, expected)
            self.assertNotIn(restored, [calls, fallback])
            for old in calls + fallback:
                client.request("GET", old["path"], headers={**old["headers"], "Authorization": f"Bearer {VIEWER}"})
                response = client.getresponse()
                self.assertEqual(response.status, 409, response.read())

    def test_local_provider_selection(self):
        config = self.root / "providers.json"
        config.write_text('["counts"]')
        with service(self.root, runs=self.root / "runs.json", providers=config) as address:
            client = self.client(address)

            def expect(health, runs):
                deadline = time.monotonic() + 4
                while True:
                    report = self.query(client, "/runtime/services", OWNER)
                    actual = self.query(client, "/capabilities", OWNER)["runs"]
                    if report["provider_reload"] == health and actual == runs:
                        return
                    self.assertLess(time.monotonic(), deadline, (report, actual))
                    time.sleep(0.05)

            expect("healthy", ["run-03"])
            self.query(client, A, OWNER, 503)
            self.query(client, B, VIEWER, 403)
            config.write_text('["fixture","unknown"]')
            expect("rejected", ["run-03"])
            self.query(client, "/progress/run-03", OWNER)
            config.write_text('["fixture","counts"]')
            expect("healthy", ["run-01", "run-02", "run-03"])
            self.query(client, A, VIEWER)
            config.write_text('["counts","counts"]')
            expect("rejected", ["run-01", "run-02", "run-03"])
            config.write_text("[]")
            expect("healthy", [])

    def test_reload_health_and_recovery(self):
        config = self.root / "recipes.json"
        shutil.copyfile("compositions.json", config)
        with service(self.root, compositions=config, reload=True) as address:
            client = self.client(address)

            def expect(state):
                deadline = time.monotonic() + 4
                while True:
                    report = self.query(client, "/runtime/services", OWNER)
                    self.assertEqual(report["services"]["workspace"]["state"], "ready")
                    if report["composition_reload"] == state:
                        return
                    self.assertLess(time.monotonic(), deadline, report)
                    time.sleep(0.05)

            expect("healthy")
            config.write_text("[")
            expect("rejected")
            self.query(client, "/compositions/overview/run-01", OWNER)
            config.write_text("[]")
            expect("healthy")
            self.query(client, "/compositions/overview/run-01", OWNER, 404)

    def test_discover_and_invoke_published_contracts(self):
        access = self.root / "access.json"
        rule = dict(generation=13, viewer=True, owner=True)
        access.write_text(json.dumps({"run-01": rule, "run-02": rule}))
        with service(self.root, access=access) as address:
            client = self.client(address)
            def discover(path):
                return self.query(client, path, VIEWER)["contracts_by_run"]

            standard = discover("/capabilities")
            self.assertEqual(list(standard), ["run-01"])
            self.assertEqual(len(standard["run-01"]), 1)
            summary = standard["run-01"][0]
            self.assertEqual(summary["description"]["contract"], dict(name="progress.summary", version=1))
            advanced = discover("/capabilities/advanced")["run-01"]
            self.assertEqual(len(advanced), 2)
            for item in advanced:
                request = item["request"]
                self.assertEqual(request["headers"]["X-Nexus-Generation"], "13")
                self.assertIn("X-Nexus-Binding", request["headers"])
                self.assertEqual(item["effect"], "read-only")
                self.assertNotIn("population", json.dumps(item))
                client.request(request["method"], request["path"], headers={
                    **request["headers"], "Authorization": f"Bearer {VIEWER}"})
                response = client.getresponse()
                self.assertEqual(response.status, 200)
                result = json.loads(response.read())
                legacy = self.query(client, "/" + item["permission"] + "/run-01", VIEWER)
                for value in (result, legacy):
                    value["status"].pop("read_at_ms")
                self.assertEqual(result["request"], request)
                self.assertEqual(result, legacy)

            path = summary["request"]["path"]
            self.query(client, path, None, 401)
            self.query(client, path.replace("run-01", "run-02"), VIEWER, 403)
            self.query(client, path.replace("/1/", "/2/"), VIEWER, 404)
            self.query(client, path, OWNER, 405, "POST")
            rule.update(generation=14)
            access.write_text(json.dumps({"run-01": rule}))
            client.request("GET", path, headers={**summary["request"]["headers"],
                           "Authorization": f"Bearer {VIEWER}"})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())
            rule.update(viewer=["read-counts"])
            access.write_text(json.dumps({"run-01": rule}))
            self.assertEqual(discover("/capabilities"), {})
            self.assertEqual(discover("/capabilities/advanced")["run-01"][0]["permission"], "read-counts")
            self.query(client, path, VIEWER, 403)

    def preflight(self, client, calls, expected=200, token=VIEWER, path="/plans/validate"):
        headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
        client.request("POST", path, json.dumps({"calls": calls}), headers)
        response = client.getresponse()
        body = response.read()
        self.assertEqual(response.status, expected, body)
        if expected == 200:
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            return json.loads(body)
        self.assertNotIn(b"calls", body)

    def test_discovered_invocation_protocol(self):
        with service(self.root) as address:
            client = self.client(address)
            for token in (VIEWER, OWNER):
                info = self.query(client, "/capabilities", token)["invocation"]
                self.assertTrue(info["direct"])
                self.assertIsNone(info["batch"])

        access = self.root / "access.json"
        def allow(actions):
            access.write_text(json.dumps({"run-01": dict(generation=1, viewer=actions, owner=True)}))
        allow(["research-status"])
        with service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            for path in ("/capabilities", "/capabilities/advanced", "/capabilities/all"):
                self.assertEqual(self.query(client, path, PLANNER)["runs"], [])
                self.assertEqual(self.query(client, path, VIEWER)["runs"], ["run-01"])
            allow(["read-counts"])
            catalog = self.query(client, "/capabilities/all", PLANNER)
            info = catalog["invocation"]
            self.assertFalse(info["direct"])
            self.assertTrue(self.query(client, "/capabilities/all", VIEWER)["invocation"]["direct"])
            batch = info["batch"]
            self.assertTrue(batch["approval_required"])
            self.assertNotIn("confirmation", json.dumps(info))
            calls = [catalog["contracts_by_run"]["run-01"][0]["request"]]
            self.query(client, calls[0]["path"], PLANNER, 401)
            self.preflight(client, calls * info["max_calls"], token=PLANNER, path=info["validate"]["path"])
            self.preflight(client, calls * (info["max_calls"] + 1), 400, PLANNER, info["validate"]["path"])
            receipt = self.preflight(client, calls, token=PLANNER, path=batch["prepare"]["path"])
            self.assertEqual(receipt["expires_in_seconds"], batch["ttl_seconds"])
            def follow(action, expected=200):
                endpoint = batch[action]
                return self.query(client, endpoint["path"].format(id=receipt["id"]),
                                  PLANNER, expected, endpoint["method"])
            self.assertEqual(follow("status"), {"approved": False})
            follow("execute", 403)
            follow("cancel")
            follow("status", 404)
            receipt = self.preflight(client, calls, token=PLANNER, path=batch["prepare"]["path"])
            base = "/plans/" + receipt["id"]
            review = self.query(client, base + "/review", APPROVER)
            client.request("POST", base + "/approve", headers={
                "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
            response = client.getresponse()
            self.assertEqual(response.status, 200, response.read())
            self.assertTrue(follow("status")["approved"])
            self.assertIn("counts", follow("execute")["results"][0]["status"])
            follow("execute", 404)

    def test_planner_requires_approval_and_live_provider(self):
        config = self.root / "providers.json"
        config.write_text('["fixture"]')
        with service(self.root, providers=config, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
            self.assertEqual(list(catalog), ["run-01"])
            calls = [catalog["run-01"][0]["request"]]
            self.preflight(client, calls, token=PLANNER)
            for path in (A, "/progress/run-01", calls[0]["path"], "/runtime/services"):
                self.query(client, path, PLANNER, 401)
            self.preflight(client, [{**calls[0], "path": calls[0]["path"].replace("run-01", "run-02")}],
                           403, PLANNER, "/plans/prepare")

            def approved():
                receipt = self.preflight(client, calls, token=PLANNER, path="/plans/prepare")
                base = "/plans/" + receipt["id"]
                review = self.query(client, base + "/review", APPROVER)
                self.assertEqual(review["caller"], "planner")
                self.query(client, base + "/approve", PLANNER, 401, "POST")
                client.request("POST", base + "/approve", headers={
                    "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
                response = client.getresponse()
                self.assertEqual(response.status, 200, response.read())
                return base + "/execute"

            cancelled = approved().removesuffix("/execute")
            self.query(client, cancelled + "/cancel", VIEWER, 404, "POST")
            self.assertEqual(self.query(client, cancelled + "/status", PLANNER), {"approved": True})
            self.query(client, cancelled + "/cancel", PLANNER, 200, "POST")
            self.query(client, cancelled + "/review", APPROVER, 404)
            self.query(client, cancelled + "/execute", PLANNER, 404, "POST")
            pending = self.preflight(client, calls, token=PLANNER, path="/plans/prepare")
            status = "/plans/" + pending["id"] + "/status"
            self.assertEqual(self.query(client, status, PLANNER), {"approved": False})
            execute = approved()
            self.query(client, execute, VIEWER, 404, "POST")
            for enabled in [[], ["fixture"]]:
                config.write_text(json.dumps(enabled))
                deadline = time.monotonic() + 4
                while bool(self.query(client, "/capabilities", PLANNER)["runs"]) != bool(enabled):
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.04)
            self.query(client, status, PLANNER, 409)
            self.query(client, status, PLANNER, 404)
            self.query(client, execute, PLANNER, 409, "POST")
            self.preflight(client, calls, 409, PLANNER, "/plans/prepare")
            client.request("GET", calls[0]["path"], headers={**calls[0]["headers"], "Authorization": f"Bearer {VIEWER}"})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())
            catalog = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
            calls = [catalog["run-01"][0]["request"]]
            self.assertEqual(len(self.query(client, approved(), PLANNER, 200, "POST")["results"]), 1)

    def test_one_shot_batch(self):
        access = self.root / "access.json"
        def generation(number):
            access.write_text(json.dumps({"run-01": dict(generation=number, owner=True, viewer=True)}))
        generation(1)
        with service(self.root) as address:
            self.preflight(self.client(address), [], 404, path="/plans/prepare")
        with service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities/all", VIEWER)["contracts_by_run"]["run-01"]
            items = {i["description"]["contract"]["name"]: i for i in catalog}
            published = [items[name] for name in ("progress.summary", "composition.overview", "progress.summary")]
            calls = [item["request"] for item in published]
            def prepare():
                receipt = self.preflight(client, calls, path="/plans/prepare")
                self.assertNotIn("confirmation", receipt)
                base = "/plans/" + receipt["id"]
                review = self.query(client, base + "/review", APPROVER)
                self.assertEqual(review["calls"], published)
                self.assertEqual(review["caller"], "viewer")
                self.assertEqual(review["providers"], {"run-01": "fixture"})
                self.assertEqual(review["generation_by_run"], {"run-01": "1"})
                self.assertEqual(review["permission_sets_by_run"], {"run-01": [["progress", "read-counts"]]})
                return base, review["confirmation"]

            def approve(base, confirmation, expected=200):
                client.request("POST", base + "/approve", headers={
                    "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": confirmation})
                response = client.getresponse()
                self.assertEqual(response.status, expected, response.read())

            base, confirmation = prepare()
            generation(2)
            approve(base, confirmation, 409)
            generation(1)
            self.query(client, base + "/review", APPROVER, 404)

            base, confirmation = prepare()
            access.write_text("{}")
            body = self.query(client, base + "/review", APPROVER, 403)
            self.assertNotIn(b"confirmation", body)
            generation(1)
            approve(base, confirmation, 404)

            base, confirmation = prepare()
            status = base + "/status"
            self.query(client, status, OWNER, 404)
            self.query(client, status, APPROVER, 401)
            self.assertEqual(self.query(client, status, VIEWER), {"approved": False})
            access.write_text("{")
            approve(base, confirmation, 503)
            generation(1)
            approve(base, confirmation)
            self.assertEqual(self.query(client, status, VIEWER), {"approved": True})
            generation(2)
            self.query(client, status, VIEWER, 409)
            generation(1)
            self.query(client, base + "/execute", VIEWER, 404, "POST")

            # Before the first successful read no directory handle has been pinned.
            copy = shutil.copytree(self.root / "a", self.root / "copy")
            for change in ({"directory": str(copy.resolve())}, {"viewer": ["progress", "read-counts"]}):
                base, confirmation = prepare()
                approve(base, confirmation)
                rule = dict(generation=1, owner=True, viewer=True)
                rule.update(change)
                access.write_text(json.dumps({"run-01": rule}))
                self.query(client, base + "/execute", VIEWER, 409, "POST")
                self.query(client, base + "/execute", VIEWER, 404, "POST")
                generation(1)

            base, confirmation = prepare()
            other, second = prepare()
            execute = base + "/execute"
            self.query(client, base + "/review", VIEWER, 401)
            self.query(client, base + "/approve", OWNER, 401, "POST")
            self.query(client, execute, VIEWER, 403, "POST")
            approve(base, second, 403)
            approve(other, second)
            self.query(client, other + "/reject", APPROVER, 200, "POST")
            self.query(client, other + "/execute", VIEWER, 404, "POST")
            approve(base, confirmation)
            self.query(client, execute, APPROVER, 401, "POST")
            self.query(client, execute, OWNER, 404, "POST")
            self.preflight(client, calls[::-1], 400, path=execute)
            # Unrelated runs do not participate in this approval.
            access.write_text(json.dumps({
                "run-01": dict(generation=1, owner=True, viewer=True),
                "run-02": dict(generation=2, owner=True, viewer=False),
            }))
            batch = self.query(client, execute, VIEWER, 200, "POST")
            self.assertEqual(batch["plan_id"], base.split("/")[-1])
            results = batch["results"]
            self.assertEqual([r["index"] for r in results], [0, 1, 2])
            self.assertEqual([r["request"] for r in results], calls)
            self.assertNotIn(confirmation, json.dumps(batch))
            self.assertNotIn(VIEWER, json.dumps(batch))
            self.assertEqual([r.get("composition") for r in results], [None, published[1]["composition"], None])
            self.query(client, execute, VIEWER, 404, "POST")

            base, confirmation = prepare()
            approve(base, confirmation)
            generation(2)
            body = self.query(client, base + "/execute", VIEWER, 409, "POST")
            self.assertNotIn(b"results", body)
            self.query(client, base + "/execute", VIEWER, 404, "POST")

    def test_minimal_permission_sets(self):
        access = self.root / "access.json"
        def grant(actions):
            access.write_text(json.dumps({"run-01": dict(generation=1, owner=True, viewer=actions)}))
        grant(True)
        with service(self.root, access=access, approval=True) as address:
            client = self.client(address)
            def catalog():
                by_run = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]
                return {i["description"]["contract"]["name"]: i for i in by_run.get("run-01", [])}
            items = catalog()
            counts = ["progress", "read-counts"]
            status = ["progress", "research-status"]
            self.assertCountEqual(items["progress.summary"]["permission_sets"], [status, counts])
            self.assertEqual(items["progress.counts"]["permission_sets"], [["read-counts"]])
            self.assertEqual(items["composition.brief"]["permission_sets"], [status])
            self.assertEqual(items["composition.overview"]["permission_sets"], [counts])
            for name, item in items.items():
                for permissions in item["permission_sets"]:
                    grant(permissions)
                    entry = catalog()[name]
                    self.assertEqual(entry["permission_sets"], [permissions])
                    self.assertEqual(self.preflight(client, [entry["request"]], token=PLANNER)["calls"], [entry])
                    self.query(client, entry["request"]["path"], VIEWER)
                    for missing in permissions:
                        grant([op for op in permissions if op != missing])
                        self.assertNotIn(name, catalog())
                        self.preflight(client, [entry["request"]], 403, PLANNER)
                        self.query(client, entry["request"]["path"], VIEWER, 403)

    def test_mixed_preflight_and_composition_dispatch(self):
        access = self.root / "access.json"
        rule = dict(generation=1, owner=True, viewer=["progress", "read-counts"])
        access.write_text(json.dumps({"run-01": rule, "run-02": rule}))
        with service(self.root, access=access) as address:
            client = self.client(address)
            def catalog(token):
                return self.query(client, "/capabilities/all", token)["contracts_by_run"]
            def entries(items):
                return {i["description"]["contract"]["name"]: i for i in items}
            visible = catalog(VIEWER)
            self.assertEqual(list(visible), ["run-01"])
            items = entries(visible["run-01"])
            self.assertEqual(set(items), {"progress.summary", "progress.counts", "composition.overview"})
            published = [items["progress.summary"], items["composition.overview"]]
            calls = [item["request"] for item in published]
            review = self.preflight(client, calls)
            self.assertEqual(review, dict(calls=published, executed=False, authorization_granted=False))
            request = calls[-1]
            client.request("GET", request["path"], headers={**request["headers"],
                           "Authorization": f"Bearer {VIEWER}"})
            response = client.getresponse()
            self.assertEqual(response.status, 200)
            result = json.loads(response.read())
            self.assertEqual(result["composition"], published[-1]["composition"])
            self.assertIn("description", result["status"])
            owner = catalog(OWNER)
            self.preflight(client, calls + [entries(owner["run-01"])["composition.brief"]["request"]], 403)
            self.preflight(client, calls + [owner["run-02"][0]["request"]], 403)
            stale = dict(request["headers"])
            stale["X-Nexus-Composition-Revision"] = "old"
            self.preflight(client, [dict(request, headers=stale)], 409)
            rule.update(generation=2)
            access.write_text(json.dumps({"run-01": rule}))
            self.preflight(client, calls, 409)
            access.write_text("{}")
            self.preflight(client, calls, 403)

    def test_preflight_never_runs_provider(self):
        with service(self.root, runtime=self.root / "missing-runtime") as address:
            client = self.client(address)
            items = self.query(client, "/capabilities/all", VIEWER)["contracts_by_run"]["run-01"]
            calls = [i["request"] for i in items]
            self.assertEqual(self.preflight(client, calls)["calls"], items)
            legacy = dict(calls[0]["headers"])
            del legacy["X-Nexus-Binding"]
            self.preflight(client, [dict(calls[0], headers=legacy)], 400)
            stale = dict(legacy, **{"X-Nexus-Binding": "stale"})
            self.preflight(client, [dict(calls[0], headers=stale)], 409)
            client.request("GET", calls[0]["path"], headers={**stale, "Authorization": f"Bearer {VIEWER}"})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())
            self.preflight(client, calls, 401, token="invalid")
            self.preflight(client, [], 400)
            self.preflight(client, calls[:1] * 33, 400)
            self.preflight(client, [dict(calls[0], path="x" * 32768)], 413)
            self.preflight(client, [dict(calls[0], method="POST")], 400)
            self.preflight(client, [dict(calls[0], path="https://example.invalid/")], 400)
            self.preflight(client, [dict(calls[0], headers={"Authorization": "ignored"})], 400)
            self.preflight(client, [dict(calls[0], command="ignored")], 400)

    def test_steps_follow_permissions(self):
        access = self.root / "access.json"
        rule = dict(generation=1, viewer=["progress", "read-counts"], owner=True)
        access.write_text(json.dumps({"run-01": rule, "run-02": rule}))
        with service(self.root, access=access) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities", VIEWER)
            steps = catalog["steps_by_run"]
            self.assertEqual(list(steps), ["run-01"])
            self.assertEqual([item["id"] for item in steps["run-01"]],
                             ["read-counts", "summarize", "describe", "exceptions"])
            self.assertEqual(steps["run-01"][0]["signature"],
                             dict(input="run", output="counts", permission="read-counts"))
            self.query(client, "/compositions/brief/run-01", VIEWER, 403)
            rule.update(generation=2, viewer=["read-counts"])
            access.write_text(json.dumps({"run-01": rule}))
            catalog = self.query(client, "/capabilities", VIEWER)
            self.assertEqual(catalog["steps_by_run"], {"run-01": []})
            self.query(client, "/compositions/overview/run-01", VIEWER, 403)

    def assert_config_rejected(self, key, path):
        env = dict(os.environ, NEXUS_OWNER=OWNER, NEXUS_VIEWER=VIEWER, NEXUS_FIXTURES=str(self.root))
        for option in ("NEXUS_RUNS", "NEXUS_COMPOSITIONS", "NEXUS_RELOAD_COMPOSITIONS"):
            env.pop(option, None)
        env[key] = str(path)
        result = subprocess.run([BINARY], env=env, capture_output=True, timeout=3)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(result.stdout)

    def test_startup_config_limit(self):
        runs = self.root / "runs.json"
        compositions = self.root / "compositions.json"
        compositions.write_bytes(Path("compositions.json").read_bytes())
        for path in (runs, compositions):
            path.write_bytes(path.read_bytes().ljust(1024 * 1024))
        with service(self.root, runs=runs, compositions=compositions) as address:
            self.query(self.client(address), "/compositions/overview/run-03", OWNER)
        for key, path in (("NEXUS_RUNS", runs), ("NEXUS_COMPOSITIONS", compositions)):
            with self.subTest(option=key):
                path.write_bytes(path.read_bytes() + b" ")
                self.assert_config_rejected(key, path)

    @unittest.skipUnless(os.name == "posix", "requires a named pipe")
    def test_startup_rejects_pipes_without_waiting_for_writer(self):
        pipe = self.root / "pipe"
        os.mkfifo(pipe)
        for key in ("NEXUS_RUNS", "NEXUS_COMPOSITIONS"):
            with self.subTest(option=key):
                self.assert_config_rejected(key, pipe)

    def test_invalid_registry(self):
        registry = self.root / "runs.json"
        first = json.loads(registry.read_text())[0]
        for invalid in [[first, first], [dict(first, directory="../secret")],
                        [dict(first, provider="command")], [dict(first, id="run-02")]]:
            registry.write_text(json.dumps(invalid))
            self.assert_config_rejected("NEXUS_RUNS", registry)

    def test_independent_population(self):
        registry = self.root / "runs.json"
        path = self.root / "c/counts.json"
        doc = json.loads(path.read_text())
        with service(self.root, runs=registry) as address:
            client = self.client(address)
            raw = self.query(client, "/read-counts/run-03", OWNER)["status"]
            self.assertIsNone(raw["finished"])
            self.assertEqual(raw["counts"], doc["counts"])
            self.assertEqual(raw["scope"], "whole")
            self.assertGreater(raw["read_at_ms"], 0)
            self.query(client, "/research-status/run-03", OWNER, 404)
            self.query(client, "/read-counts/run-03", VIEWER, 403)
            self.query(client, "/compositions/brief/run-03", OWNER, 403)
            for bad in [dict(doc, scope="window"), dict(doc, counts={"total": 4}),
                        dict(doc, counts=dict(doc["counts"], failed=-1)),
                        dict(doc, counts=dict(doc["counts"], total=3))]:
                path.write_text(json.dumps(bad))
                for route in ["read-counts", "progress", "compositions/overview"]:
                    self.query(client, "/" + route + "/run-03", OWNER, 502)
            path.write_bytes(b" " * 65537)
            self.assertEqual(self.query(client, "/read-counts/run-03", OWNER, 502), b"output_limit")
            path.write_text(json.dumps(dict(doc, source="other")))
            self.query(client, "/progress/run-03", OWNER, 409)

    def test_cross_provider_permissions(self):
        registry = self.root / "runs.json"
        access = self.root / "access.json"
        rule = dict(generation=1, owner=["read-counts", "progress"], viewer=False)
        access.write_text(json.dumps({"run-01": rule, "run-03": rule}))
        with service(self.root, access=access, runs=registry) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities", OWNER)
            self.assertEqual(catalog["providers"], {"run-01": "fixture", "run-03": "counts"})
            self.assertEqual(catalog["compositions_by_run"], {"run-01": ["overview"], "run-03": ["overview"]})
            self.query(client, A, OWNER, 403)
            self.query(client, "/compositions/brief/run-01", OWNER, 403)
            base = "/compositions/overview/"
            self.query(client, base + "run-01", OWNER)
            self.query(client, base + "run-03", OWNER)
            access.write_text(json.dumps({"run-03": rule}))
            self.query(client, base + "run-01", OWNER, 403)
            self.query(client, base + "run-03", OWNER)

    def test_granted_prerequisite_must_exist_on_same_provider(self):
        registry = self.root / "runs.json"
        access = self.root / "access.json"
        rule = dict(generation=1, owner=["progress", "research-status"], viewer=False)
        access.write_text(json.dumps({"run-01": rule, "run-03": rule}))
        with service(self.root, access=access, runs=registry) as address:
            client = self.client(address)
            catalog = self.query(client, "/capabilities", OWNER)
            self.assertEqual(catalog["actions_by_run"], {"run-01": ["progress", "research-status"]})
            self.assertEqual(catalog["actions"], ["progress", "research-status"])
            self.query(client, "/progress/run-01", OWNER)
            self.query(client, "/progress/run-03", OWNER, 403)
            self.query(client, "/compositions/overview/run-03", OWNER, 403)
            access.write_text(json.dumps({"run-03": dict(rule, generation=2, owner=["progress", "read-counts"])}))
            self.assertEqual(self.query(client, "/capabilities", OWNER)["actions"], ["progress", "read-counts"])
            self.query(client, "/compositions/overview/run-03", OWNER)

    def test_nested_approval_tracks_transitive_revisions(self):
        config = self.root / "recipes.json"
        definitions = json.loads(Path("compositions.json").read_bytes())
        definitions.extend([
            dict(id="digest", label="digest", steps=[dict(organize="report", inputs=["brief", "exceptions"])]),
            dict(id="bundle", label="bundle", steps=[dict(join=["digest", "brief"])]),
        ])
        config.write_text(json.dumps(definitions))
        with service(self.root, compositions=config, reload=True, approval=True) as address:
            client = self.client(address)

            def catalog():
                items = self.query(client, "/capabilities/all", PLANNER)["contracts_by_run"]["run-01"]
                return {item["composition"]["id"]: item for item in items if "composition" in item}

            def prepare(item, approve=False):
                receipt = self.preflight(client, [item["request"]], token=PLANNER, path="/plans/prepare")
                base = "/plans/" + receipt["id"]
                review = self.query(client, base + "/review", APPROVER)
                self.assertEqual(review["calls"], [item])
                if approve:
                    client.request("POST", base + "/approve", headers={
                        "Authorization": f"Bearer {APPROVER}", "X-Nexus-Confirmation": review["confirmation"]})
                    response = client.getresponse()
                    self.assertEqual(response.status, 200, response.read())
                return base

            before = catalog()
            pending = prepare(before["bundle"])
            approved = prepare(before["bundle"], True)
            survivor = prepare(before["brief"], True)
            current = before
            leaf = next(item for item in definitions if item["id"] == "exceptions")
            for label in ("changed", leaf["label"]):
                leaf["label"] = label
                temp = config.with_suffix(".tmp")
                temp.write_text(json.dumps(definitions))
                temp.replace(config)
                deadline = time.monotonic() + 4
                while True:
                    updated = catalog()
                    if updated["exceptions"] != current["exceptions"]:
                        break
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.04)
                for name in ("bundle", "digest", "exceptions"):
                    self.assertNotEqual(updated[name]["request"], current[name]["request"])
                    self.assertNotEqual(updated[name]["request"], before[name]["request"])
                self.assertEqual(updated["brief"], before["brief"])
                graph = updated["bundle"]["composition"]["dependencies"]
                self.assertEqual(set(graph), {"brief", "digest", "exceptions"})
                for name, node in graph.items():
                    self.assertEqual(node["revision"], updated[name]["composition"]["revision"])
                self.assertEqual(graph["exceptions"]["label"], label)
                current = updated
            self.assertEqual(self.query(client, "/plans/pending", APPROVER)["pending"], [])
            self.query(client, pending + "/review", APPROVER, 409)
            self.query(client, approved + "/execute", PLANNER, 409, "POST")
            self.query(client, approved + "/execute", PLANNER, 404, "POST")
            self.preflight(client, [before["bundle"]["request"]], 409, PLANNER)
            fresh = prepare(current["bundle"], True)
            for base, name in [(survivor, "brief"), (fresh, "bundle")]:
                result = self.query(client, base + "/execute", PLANNER, 200, "POST")["results"][0]
                self.assertEqual(result["composition"], current[name]["composition"])

    def test_registered_report_order_and_reload(self):
        config = self.root / "recipes.json"
        items = json.loads(Path("compositions.json").read_bytes())
        order = ["exceptions", "brief"]
        items.append(dict(id="digest", label="digest", steps=[dict(organize="report", inputs=order)]))
        config.write_text(json.dumps(items))
        access = self.root / "access.json"
        rule = dict(generation=1, owner=True, viewer=["read-counts", "progress"])
        access.write_text(json.dumps({"run-01": rule}))
        with service(self.root, access=access, compositions=config, reload=True) as address:
            client = self.client(address)
            path = "/compositions/digest/run-01"
            self.assertNotIn("digest", self.query(client, "/capabilities", VIEWER)["compositions"])
            self.query(client, path, VIEWER, 403)
            definitions = self.query(client, "/capabilities", OWNER)["compositions"]
            self.assertEqual(definitions["digest"]["organization"], "report")
            self.assertEqual(definitions["brief"]["organization"], "linear")
            result = self.query(client, path, OWNER)
            self.assertEqual(result["composition"]["inputs"], order)
            self.assertEqual(result["composition"]["organization"], "report")
            lines = []
            for name in order:
                single = self.query(client, "/compositions/" + name + "/run-01", OWNER)
                lines.append(definitions[name]["label"] + "：" + single["status"]["description"])
            self.assertEqual(result["status"]["description"], "\n".join(lines))
            order.reverse()
            config.write_text(json.dumps(items))
            deadline = time.monotonic() + 4
            while self.query(client, "/runtime/services", OWNER)["composition_reload"] != "rejected":
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.05)
            self.assertEqual(self.query(client, path, OWNER)["composition"], result["composition"])

    def test_shared_composition_dependencies(self):
        config = self.root / "recipes.json"
        access = self.root / "access.json"
        items = [
            dict(id="brief", label="brief", steps=[{"use": "alias"}, "describe"]),
            dict(id="alerts", label="alerts", steps=[{"use": "base"}, "exceptions"]),
            dict(id="alias", label="alias", steps=[{"use": "base"}]),
            dict(id="base", label="base", steps=["read-counts", "summarize"]),
            dict(id="other", label="other", steps=["research-status", "summarize"]),
        ]
        config.write_text(json.dumps(items))
        rule = dict(generation=1, owner=True, viewer=["research-status", "progress"])
        access.write_text(json.dumps({"run-01": rule, "run-03": rule}))
        with service(self.root, access=access, compositions=config, reload=True,
                     runs=self.root / "runs.json") as address:
            client = self.client(address)
            path = "/compositions/brief/run-01"
            visible = self.query(client, "/capabilities", VIEWER)
            self.assertEqual(list(visible["compositions"]), ["other"])
            self.query(client, path, VIEWER, 403)
            before = self.query(client, "/capabilities", OWNER)["compositions"]
            self.assertEqual(before["brief"]["uses"], ["alias", "base"])
            for run in ("run-01", "run-03"):
                brief = self.query(client, "/compositions/brief/" + run, OWNER)
                alerts = self.query(client, "/compositions/alerts/" + run, OWNER)
                self.assertEqual(brief["status"]["summary"], alerts["status"]["summary"])
                graph = brief["composition"]["dependencies"]
                self.assertEqual(set(graph), {"base", "alias"})
                self.assertEqual(graph["alias"]["use"], "base")
                self.assertNotIn("use", graph["base"])
                for name, node in graph.items():
                    self.assertEqual(node["revision"], before[name]["revision"])
                self.assertEqual(brief["composition"]["uses"], ["alias", "base"])
                self.assertEqual(brief["composition"]["steps"], ["read-counts", "summarize", "describe"])
            items[3]["label"] = "updated"
            config.write_text(json.dumps(items))
            deadline = time.monotonic() + 4
            while True:
                after = self.query(client, "/capabilities", OWNER)["compositions"]
                if after["base"]["label"] == "updated":
                    break
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.05)
            for name in ("base", "alias", "brief", "alerts"):
                self.assertNotEqual(before[name]["revision"], after[name]["revision"])
            updated = self.query(client, path, OWNER)["composition"]["dependencies"]
            self.assertEqual(updated["base"]["label"], "updated")
            for name, node in updated.items():
                self.assertEqual(node["revision"], after[name]["revision"])
            self.assertEqual(before["other"], after["other"])
            client.request("GET", path, headers={"Authorization": f"Bearer {OWNER}",
                           "X-Nexus-Composition-Revision": before["brief"]["revision"]})
            response = client.getresponse()
            self.assertEqual(response.status, 409, response.read())

    def test_composition_revision_across_reload(self):
        config = self.root / "recipes.json"
        definitions = json.loads(Path("compositions.json").read_bytes())
        config.write_text(json.dumps(definitions))
        with service(self.root, compositions=config, reload=True) as address:
            client = self.client(address)
            path = "/compositions/overview/run-01"

            def discover():
                return self.query(client, "/capabilities", VIEWER)["compositions"]

            def publish(items):
                candidate = config.with_suffix(".tmp")
                candidate.write_text(json.dumps(items))
                candidate.replace(config)
                deadline = time.monotonic() + 4
                while True:
                    current = discover()
                    if {k: v["label"] for k, v in current.items()} == {r["id"]: r["label"] for r in items}:
                        return current
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.05)

            def check(revision, expected, route=path):
                client.request("GET", route, headers={"Authorization": f"Bearer {VIEWER}",
                    "X-Nexus-Composition-Revision": revision, "X-Nexus-Generation": "static"})
                response = client.getresponse()
                body = response.read()
                self.assertEqual(response.status, expected, body)
                if expected == 409:
                    self.assertEqual(body, b"stale_response")
                if expected == 200:
                    self.assertEqual(json.loads(body)["composition"], {
                        "id": "overview", "revision": revision,
                        "steps": ["read-counts", "summarize", "describe"],
                    })

            first = discover()
            old = first["overview"]["revision"]
            check(old, 200)
            check(old, 403, "/compositions/brief/run-02")
            check(old, 409, "/progress/run-01")
            check(first["brief"]["revision"], 409)
            changed = [dict(r, label="updated") if r["id"] == "overview" else r for r in definitions]
            second = publish(changed)
            self.assertEqual(second["brief"], first["brief"])
            check(old, 409)
            new = second["overview"]["revision"]
            check(new, 200)
            publish([])
            check(new, 404)
            restored = publish(changed)
            check(new, 409)
            check(restored["overview"]["revision"], 200)

    def test_unpinned_receipt_and_restart(self):
        path = "/compositions/brief/run-01"
        with service(self.root) as address:
            client = self.client(address)
            result = self.query(client, path, VIEWER)
            receipt = result["composition"]
            definition = self.query(client, "/capabilities", VIEWER)["compositions"]["brief"]
            self.assertEqual(receipt, dict(id="brief", revision=definition["revision"],
                                           steps=definition["steps"]))
            self.assertNotIn("composition", self.query(client, "/progress/run-01", VIEWER))
        with service(self.root) as address:
            client = self.client(address)
            client.request("GET", path, headers={"Authorization": f"Bearer {VIEWER}",
                           "X-Nexus-Composition-Revision": receipt["revision"]})
            response = client.getresponse()
            self.assertEqual(response.status, 409)
            self.assertEqual(response.read(), b"stale_response")
            current = self.query(client, path, VIEWER)["composition"]
            self.assertNotEqual(current["revision"], receipt["revision"])
            self.assertEqual(current["steps"], receipt["steps"])

    def test_named_compositions(self):
        rule = dict(owner=True, viewer=True, generation=1)
        access = self.root / "access.json"
        access.write_text(json.dumps({"run-01": rule, "run-02": rule}))
        path = "/compositions/brief/run-01"
        with service(self.root, access=access) as address:
            client = self.client(address)
            self.query(client, path, None, 401)
            self.query(client, path + "?path=/tmp", OWNER, 400)
            self.query(client, "/compositions/other/run-01", OWNER, 404)
            self.query(client, "/compositions/brief/run-02", VIEWER, 403)
            first = self.query(client, path, VIEWER)["status"]
            self.assertIn("尚无终态 1 项", first["description"])
            self.assertEqual(first["source"], "alpha")
            self.assertEqual(first["summary"], self.query(client, "/progress/run-01", VIEWER)["status"]["summary"])
            limited = dict(rule, viewer=["research-status"])
            access.write_text(json.dumps({"run-01": limited, "run-02": rule}))
            self.query(client, path, VIEWER, 403)
            self.assertEqual(self.query(client, "/capabilities", VIEWER)["compositions"], {})
            access.write_text(json.dumps({"run-02": rule}))
            self.query(client, path, OWNER, 403)
            second = self.query(client, "/compositions/exceptions/run-02", OWNER)["status"]
            self.assertTrue(second["finished"])
            self.assertIn("合计 2 项", second["description"])
        recipes = self.root / "recipes.json"
        recipes.write_text(json.dumps([dict(id="custom", label="Custom", steps=["research-status", "summarize"])]))
        with service(self.root, compositions=recipes) as address:
            client = self.client(address)
            self.query(client, path, OWNER, 404)
            custom = self.query(client, "/compositions/custom/run-01", OWNER)["status"]
            self.assertNotIn("description", custom)
            self.assertEqual(custom["summary"], first["summary"])

    def test_capability_scope_and_revocation(self):
        path = "/capabilities"
        access = self.root / "access.json"
        both = dict(generation=1, owner=True, viewer=True)
        access.write_text(json.dumps({"run-01": both, "run-02": both}))
        with service(self.root, access=access) as address:
            client = self.client(address)
            self.query(client, path, None, 401)
            self.query(client, path + "?run=run-02", OWNER, 400)
            self.query(client, path, OWNER, 405, "POST")
            viewer = self.query(client, path, VIEWER)
            self.assertEqual(viewer["runs"], ["run-01"])
            self.assertEqual(viewer["actions"], ["progress", "research-status", "read-counts"])
            self.assertEqual(viewer["actions_by_run"], {"run-01": viewer["actions"]})
            self.assertEqual(self.query(client, path, OWNER)["runs"], ["run-01", "run-02"])
            access.write_text("{}")
            self.assertEqual(self.query(client, path, OWNER)["runs"], [])
            self.query(client, A, VIEWER, 403)
            access.write_text("broken")
            self.query(client, path, VIEWER, 503)
        with service(self.root, self.root / "missing-runtime") as address:
            catalog = self.query(self.client(address), path, VIEWER)
            self.assertEqual(catalog["actions"], ["progress", "research-status",
                                                  "research-window", "research-queue-status", "read-counts"])

    def test_discovery_pins_first_call_to_visible_generation(self):
        access = self.root / "access.json"
        start = 2**64 - 2
        rule = dict(generation=start, owner=True, viewer=True)
        hidden = dict(rule, generation=7)
        def publish():
            access.write_text(json.dumps({"run-01": rule, "run-02": hidden}))
        publish()
        with service(self.root, access=access) as address:
            client = self.client(address)
            def discover():
                return self.query(client, "/capabilities", VIEWER)["generation_by_run"]
            def invoke(token, expected):
                client.request("GET", "/compositions/overview/run-01", headers={
                    "Authorization": f"Bearer {VIEWER}", "X-Nexus-Generation": token})
                response = client.getresponse()
                body = response.read()
                self.assertEqual(response.status, expected, body)
                return body
            first = discover()
            self.assertEqual(first, {"run-01": str(start)})
            rule.update(generation=start + 1)
            publish()
            self.assertEqual(invoke(first["run-01"], 409), b"stale_response")
            current = discover()["run-01"]
            self.assertEqual(current, str(start + 1))
            self.assertEqual(json.loads(invoke(current, 200))["generation"], current)
            rule.update(viewer=False)
            publish()
            self.assertEqual(discover(), {})
            self.assertEqual(invoke(first["run-01"], 403), b"denied")
        with service(self.root) as address:
            catalog = self.query(self.client(address), "/capabilities", VIEWER)
            self.assertEqual(catalog["generation_by_run"], {"run-01": "static"})

    def test_duplicate_access_rules_fail_closed(self):
        access = self.root / "access.json"
        denied = json.dumps(dict(generation=2, owner=True, viewer=False))
        allowed = json.dumps(dict(generation=1, owner=True, viewer=True))
        with service(self.root, access=access) as address:
            client = self.client(address)
            for first, last in [(denied, allowed), (allowed, denied)]:
                access.write_text('{"run-01":' + first + ',"run-01":' + last + '}')
                self.query(client, "/capabilities", VIEWER, 503)
                self.query(client, A, VIEWER, 503)
            access.write_text('{"run-01":' + denied + '}')
            self.query(client, A, VIEWER, 403)
            self.query(client, A, OWNER)

    def test_action_permissions(self):
        access = self.root / "access.json"
        def allow(actions):
            rule = dict(generation=1, owner=True, viewer=actions)
            access.write_text(json.dumps({"run-01": rule, "run-02": rule}))

        with service(self.root, access=access) as address:
            client = self.client(address)
            allow(["research-status"])
            self.query(client, A, VIEWER)
            self.query(client, "/progress/run-01", VIEWER, 403)
            self.query(client, "/progress/run-01", OWNER)
            catalog = self.query(client, "/capabilities", VIEWER)
            self.assertEqual(catalog["actions_by_run"], {"run-01": ["research-status"]})
            for actions in [[], ["progress"], ["research-queue-status"]]:
                allow(actions)
                self.assertEqual(self.query(client, "/capabilities", VIEWER)["runs"], [])
                for path in [A, B, "/progress/run-01"]:
                    self.query(client, path, VIEWER, 403)
            allow(["research-status", "progress"])
            self.query(client, "/progress/run-01", VIEWER)
            self.query(client, "/research-window/run-01/0", VIEWER, 404)
            for invalid in [["unknown"], "true", None]:
                allow(invalid)
                self.query(client, "/capabilities", VIEWER, 503)
                self.query(client, A, VIEWER, 503)

    def test_clients_and_restart(self):
        def snapshot():
            return {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()}

        original = snapshot()
        with service(self.root) as address:
            first, second = self.client(address), self.client(address)
            a = self.query(first, A, OWNER)
            b = self.query(first, B, OWNER)
            self.assertEqual((a["run"], b["run"]), ("run-01", "run-02"))
            for result, count in [(a, 3), (b, 2)]:
                self.assertEqual(result["status"]["id"], "layout")
                self.assertEqual(result["status"]["completed"], count)
            self.assertEqual(self.query(second, A, VIEWER), a)
            first.close()
            self.assertEqual(self.query(second, A, VIEWER), a)
        with service(self.root) as address:
            fresh = self.client(address)
            self.assertEqual(self.query(fresh, A, VIEWER), a)
            self.assertEqual(self.query(fresh, B, OWNER), b)
        self.assertEqual(snapshot(), original)

    def test_progress_and_revocation(self):
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=True, generation=1)
        access.write_text(json.dumps({"run-01": grant, "run-02": grant}))
        with service(self.root, access=access) as address:
            client = self.client(address)
            a, b = "/progress/run-01", "/progress/run-02"
            first = self.query(client, a, VIEWER)["status"]
            self.assertEqual(first["summary"]["without_terminal_state"], 1)
            self.assertEqual(first["source"], "alpha")
            self.assertGreater(first["read_at_ms"], 0)
            self.query(client, b, VIEWER, 403)
            access.write_text(json.dumps({"run-02": grant}))
            self.query(client, a, VIEWER, 403)
            self.query(client, A, OWNER, 403)
            second = self.query(client, b, OWNER)["status"]
            self.assertTrue(second["finished"])
            self.assertEqual(second["summary"]["completed"], 2)
            self.assertEqual(second["summary"]["interrupted"], 1)
            access.unlink()
            self.query(client, b, OWNER, 503)
            access.write_text(json.dumps({"run-01": grant}))
            self.query(client, a, VIEWER)

    def test_access_and_fixed_actions(self):
        with service(self.root) as address:
            client = self.client(address)
            for token in [None, "wrong"]:
                self.query(client, A, token, 401)
            self.query(client, B, VIEWER, 403)
            self.query(client, A + "?path=/tmp", OWNER, 400)
            self.query(client, "/research-status/..%2Fb", OWNER, 404)
            self.query(client, "/research-local-step/run-01", OWNER, 404)
            self.query(client, A, OWNER, 405, "POST")

    def test_copy_requires_explicit_rebinding(self):
        access = self.root / "access.json"
        def register(generation, directory):
            grant = dict(owner=True, viewer=True, generation=generation,
                         directory=str(directory.resolve()))
            access.write_text(json.dumps({"run-01": grant}))

        original = self.root / "a"
        register(1, original)
        with service(self.root, access=access) as address:
            client = self.client(address)
            first = self.query(client, A, VIEWER)
            moved = original.rename(self.root / "moved")
            self.query(client, A, VIEWER, 503)
            shutil.copytree(moved, original)
            self.assertEqual(self.query(client, A, OWNER, 409), b"verify_identity")
            register(1, moved)
            self.query(client, A, VIEWER, 409)
            register(2, moved)
            rebound = self.query(client, A, VIEWER)
            self.assertEqual(rebound["status"], first["status"])
            self.assertEqual(rebound["generation"], "2")
            register(1, original)
            self.query(client, A, VIEWER, 409)
            register(3, original)
            self.query(client, A, VIEWER)

    def test_pinned_identity_across_restarts(self):
        folder = self.root / "a"
        pin = directory_id(folder)
        self.assertTrue(pin)
        access = self.root / "access.json"
        grant = dict(owner=True, viewer=True, generation=1, directory_id=pin)
        access.write_text(json.dumps({"run-01": grant}))
        with service(self.root, access=access) as address:
            first = self.query(self.client(address), A, VIEWER)
            self.assertNotIn(pin, json.dumps(first))
        moved = folder.rename(self.root / "moved")
        shutil.copytree(moved, folder)
        self.assertEqual(directory_id(moved), pin)
        self.assertNotEqual(directory_id(folder), pin)
        with service(self.root, access=access) as address:
            client = self.client(address)
            self.assertEqual(self.query(client, A, VIEWER, 409), b"verify_identity")
            grant.update(directory=str(moved.resolve()), generation=2)
            access.write_text(json.dumps({"run-01": grant}))
            self.assertEqual(self.query(client, A, VIEWER)["status"], first["status"])
            for key, value in [("directory_id", None), ("directory_Id", pin)]:
                invalid = dict(grant)
                del invalid["directory_id"]
                invalid[key] = value
                access.write_text(json.dumps({"run-01": invalid}))
                self.query(client, A, VIEWER, 503)

    def test_static_copy_and_restore(self):
        folder = self.root / "a"
        with service(self.root) as address:
            client = self.client(address)
            first = self.query(client, A, OWNER)
            saved = folder.rename(self.root / "original")
            shutil.copytree(saved, folder)
            self.query(client, A, VIEWER, 409)
            self.query(client, B, OWNER)
            folder.rename(self.root / "copy")
            saved.rename(folder)
            self.assertEqual(self.query(client, A, VIEWER), first)

    def test_missing_replaced_and_restored(self):
        folder = self.root / "a"
        saved = folder.rename(self.root / "saved")
        with service(self.root) as address:
            client = self.client(address)
            self.query(client, A, OWNER, 503)
            self.assertFalse(folder.exists())
            self.query(client, B, OWNER)
            shutil.copytree(self.root / "b", folder)
            self.assertEqual(self.query(client, A, OWNER, 409), b"verify_identity")
            (folder / "layout.json").write_text("{}")
            self.query(client, A, OWNER, 502)
            shutil.copy(saved / "layout.json", folder)
            self.query(client, A, OWNER)


if __name__ == "__main__":
    unittest.main()
