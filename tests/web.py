"""Run from the repository root after cargo build."""
import json
import shutil
import tempfile
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

import readonly as api
import runtime


class Workspace(unittest.TestCase):
    def test_visual_draft_and_registration(self):
        with tempfile.TemporaryDirectory() as folder, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            root = Path("fixtures")
            registry = root / "runs.json"
            exported = Path(folder) / "composition.json"
            with api.service(root, runs=registry) as address:
                page = browser.new_page(viewport={"width": 360, "height": 800})
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["3 / 4", "2 / 4", "2 / 4"])
                requests = []
                page.on("request", lambda req: requests.append(req.url))
                page.locator("#builder summary").click()
                flow = page.locator("#flow select")
                expect(page.locator("#export")).to_be_disabled()
                flow.first.select_option("research-status")
                expect(page.locator("#preview")).to_contain_text("2 / 3")
                expect(page.locator("#apply")).to_be_disabled()
                flow.first.select_option("read-counts")
                expect(page.locator("#preview")).to_contain_text("3 / 3")
                flow.nth(1).select_option("summarize")
                flow.nth(2).select_option("exceptions")
                expect(page.locator("#apply")).to_be_disabled()
                expect(page.locator("#preview")).to_contain_text("尚未登记")
                self.assertTrue(page.evaluate("document.documentElement.scrollWidth <= innerWidth"))
                with page.expect_download() as download:
                    page.locator("#export").click()
                download.value.save_as(exported)
                definition, = json.loads(exported.read_text(encoding="utf-8"))
                self.assertEqual(set(definition), {"id", "label", "steps"})
                self.assertEqual(definition["steps"], ["read-counts", "summarize", "exceptions"])
                flow.nth(2).select_option("describe")
                expect(page.locator("#apply")).to_be_enabled()
                self.assertEqual(requests, [])
                page.locator("#apply").click()
                expect(page.locator("#recipe")).to_have_value("overview")
                expect(page.locator(".description").last).to_contain_text("失败 1 项")
                page.locator("#builder summary").click()
                flow.first.select_option("research-status")
                expect(flow).to_have_count(2)
                page.locator("#restore").click()
                expect(flow.nth(2)).to_have_value("describe")
                page.locator("#leave").click()
                expect(flow).to_have_count(0)
                expect(page.locator("#preview")).to_be_empty()
                page.close()
            with api.service(root, runs=registry, compositions=exported) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                page.locator("#recipe").select_option(definition["id"])
                expect(page.locator(".description").last).to_contain_text("合计 2 项")
            browser.close()

    def test_portable_view(self):
        with tempfile.TemporaryDirectory() as folder, sync_playwright() as pw:
            root = Path(folder)
            access = root / "access.json"
            grant = dict(generation=1, owner=True, viewer=True)
            both = json.dumps({"run-01": grant, "run-02": grant})
            access.write_text(both)
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            with api.service(Path("fixtures"), access=access) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["3 / 4", "2 / 4"])
                with page.expect_download() as download:
                    page.locator("#save").click()
                view = root / "view.json"
                download.value.save_as(view)
                self.assertEqual(json.loads(view.read_text()),
                                 {"format": "wex-progress-v1", "runs": ["run-01", "run-02"]})
                page.locator("#choose input").first.uncheck()
                expect(page.locator("h2")).to_have_text(["run-02"])
                page.locator("#file").set_input_files(view)
                expect(page.locator("h2")).to_have_text(["run-01", "run-02"])
                page.locator("#leave").click()
                requests = []
                page.on("request", lambda request: requests.append(request.url))
                page.locator("#token").fill(api.VIEWER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text("3 / 4")
                page.locator("#file").set_input_files(view)
                expect(page.locator("#message")).to_contain_text("未获授权")
                expect(page.locator("h2")).to_have_text("run-01")
                self.assertFalse(any("run-02" in url for url in requests))
                view.write_text('{"format":"wex-progress-v1","runs":["../../other"]}')
                page.locator("#file").set_input_files(view)
                expect(page.locator("#message")).to_contain_text("检查格式")
                expect(page.locator("h2")).to_have_text("run-01")
                access.write_text("{}")
                page.locator("#refresh").click()
                expect(page.locator("#message")).to_contain_text("没有获准")
                expect(page.locator("article")).to_have_count(0)
                access.write_text(both)
                page.locator("#refresh").click()
                expect(page.locator("article b")).to_have_text("3 / 4")
            browser.close()

    def test_compare(self):
        with tempfile.TemporaryDirectory() as folder, sync_playwright() as pw:
            root = shutil.copytree("fixtures", Path(folder) / "fixtures")
            access = Path(folder) / "access.json"
            grant = dict(generation=1, owner=True, viewer=True)
            access.write_text(json.dumps({"run-01": grant, "run-02": grant}))
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            with api.service(root, access=access) as address:
                page = browser.new_page()
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                response = page.goto("http://" + address)
                self.assertIn("frame-ancestors 'none'", response.headers["content-security-policy"])
                expect(page.locator("article")).to_have_count(0)
                first, second = page.locator("article").first, page.locator("article").nth(1)
                token = page.locator("#token")

                def login(value):
                    token.fill(value)
                    token.press("Enter")

                login("x" * 32)
                expect(page.locator("#message")).to_contain_text("会话无效")
                login(api.OWNER)
                expect(first.locator(".note")).to_contain_text("合成文件")
                expect(first.locator("b")).to_have_text("3 / 4")
                expect(second.locator("b")).to_have_text("2 / 4")
                expect(second.locator("dd")).to_have_text(["2", "1", "1", "0"])
                expect(second.locator(".archive")).to_have_text("已归档")
                self.assertNotIn(api.OWNER, page.content() + page.url)
                self.assertEqual(page.evaluate("localStorage.length + sessionStorage.length"), 0)
                self.assertEqual(first.bounding_box()["y"], second.bounding_box()["y"])
                page.set_viewport_size({"width": 360, "height": 800})
                self.assertGreater(second.bounding_box()["y"], first.bounding_box()["y"])
                self.assertTrue(page.evaluate("document.documentElement.scrollWidth <= innerWidth"))

                saved = (root / "b").rename(root / "offline")
                page.locator("#refresh").click()
                expect(second).to_contain_text("不可用")
                expect(second.locator("b")).to_be_empty()
                expect(first.locator("b")).to_have_text("3 / 4")
                shutil.copytree(saved, root / "b")
                second.locator(".row button").click()
                expect(second).to_contain_text("来源身份不符")
                expect(second.locator("dl")).to_be_empty()
                expect(first.locator("b")).to_have_text("3 / 4")
                (root / "b").rename(root / "clone")
                saved.rename(root / "b")
                second.locator(".row button").click()
                expect(second.locator("b")).to_have_text("2 / 4")

                access.write_text(json.dumps({"run-01": grant}))
                second.locator(".row button").click()
                expect(second).to_contain_text("无权")
                expect(second.locator("dl")).to_be_empty()
                expect(page.locator("#save")).to_be_disabled()
                page.locator("#refresh").click()
                expect(page.locator("article")).to_have_count(1)
                expect(page.locator("h2")).to_have_text("run-01")
                page.locator("#leave").click()
                expect(page.locator("article")).to_have_count(0)
                expect(token).to_have_value("")
                access.write_text(json.dumps({"run-01": grant, "run-02": grant}))
                login(api.VIEWER)
                expect(first.locator("b")).to_have_text("3 / 4")
                expect(page.locator("article")).to_have_count(1)
                page.reload()
                expect(token).to_have_value("")
                expect(page.locator("article")).to_have_count(0)
                self.assertEqual(errors, [])
            browser.close()


@unittest.skipUnless(runtime.RUNTIME and runtime.GRID, "set WEX_RUNTIME and WEX_GRID")
class LiveWorkspace(unittest.TestCase):
    setUp = api.ReadOnly.setUp
    register = runtime.Runtime.register
    prepare = runtime.Runtime.prepare

    def test_mixed_sources(self):
        sp, grid = self.prepare()
        sp("a", "research-create", "layout", data=grid)
        sp("a", "research-local-step", "layout", "128")
        shutil.copy("fixtures/b/layout.json", self.root / "b/layout.json")
        registry = self.root / "runs.json"
        runs = json.loads(registry.read_text())
        runs[0]["provider"] = "wex-sp"
        registry.write_text(json.dumps(runs))
        access = self.root.parent / "policy.json"
        rule = dict(owner=True, viewer=False, generation=1)
        access.write_text(json.dumps({run["id"]: rule for run in runs}))
        before, _ = runtime.snapshot(self.root)
        with api.service(self.root, runtime.RUNTIME, access, runs=registry) as address, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            page = browser.new_page()
            page.goto("http://" + address)
            page.locator("#token").fill(api.OWNER)
            page.locator("#token").press("Enter")
            page.locator("#recipe").select_option("overview")
            expect(page.locator("#pipeline")).to_contain_text("读取整体计数")
            expect(page.locator("article b")).to_have_text(["3 / 4", "2 / 4", "2 / 4"])
            cards = page.locator("article")
            expect(cards.first.locator(".note")).to_contain_text("WEX-SP")
            expect(cards.nth(1).locator(".note")).to_contain_text("合成文件")
            expect(cards.last.locator(".note")).to_contain_text("独立计数")
            expect(cards.last.locator(".archive")).to_have_text("归档状态未知")
            expect(cards.last.locator(".description")).to_contain_text("失败 1 项")
            expect(cards.last.locator("details")).to_be_hidden()
            view = self.root.parent / "mix.json"
            with page.expect_download() as saved:
                page.locator("#save").click()
            saved.value.save_as(view)
            page.locator("#recipe").select_option("brief")
            expect(page.locator("#choose input").last).to_be_disabled()
            expect(page.locator("h2")).to_have_text(["run-01", "run-02"])
            access.write_text(json.dumps({"run-03": rule}))
            page.locator("#file").set_input_files(view)
            expect(page.locator("h2")).to_have_text(["run-03"])
            expect(cards.first.locator(".description")).to_contain_text("失败 1 项")
            expect(page.locator("#message")).to_contain_text("未获授权")
            browser.close()
        self.assertEqual(runtime.snapshot(self.root)[0], before)

    def test_named_view_across_sessions(self):
        sp, grid = self.prepare()
        for folder in ("a", "b"):
            sp(folder, "research-create", "layout", data=grid)
        sp("a", "research-local-step", "layout", "128")
        view = self.root.parent / "brief.json"
        before, _ = runtime.snapshot(self.root)
        with sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            with api.service(self.root, runtime.RUNTIME) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                page.locator("#recipe").select_option("brief")
                notes = page.locator(".description")
                expect(notes.first).to_contain_text("尚无终态 1 项")
                expect(notes.last).to_contain_text("尚无终态 4 项")
                with page.expect_download() as download:
                    page.locator("#save").click()
                download.value.save_as(view)
                self.assertEqual(json.loads(view.read_text()), dict(
                    format="wex-progress-v2", composition="brief",
                    steps=["research-status", "summarize", "describe"], runs=["run-01", "run-02"]))
                page.locator("#leave").click()
                page.locator("#token").fill(api.VIEWER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["3 / 4"])
                page.locator("#file").set_input_files(view)
                expect(page.locator("#message")).to_contain_text("未获授权")
                expect(notes).to_have_count(1)
                expect(notes).to_contain_text("尚无终态 1 项")
                changed = json.loads(view.read_text())
                changed["steps"][-1] = "exceptions"
                other = view.with_name("other.json")
                other.write_text(json.dumps(changed))
                page.locator("#file").set_input_files(other)
                expect(page.locator("#message")).to_contain_text("步骤已变化")
                expect(page.locator("article")).to_have_count(0)
                page.locator("#recipe").select_option("brief")
                expect(notes).to_contain_text("尚无终态 1 项")
                page.close()
            empty = self.root.parent / "empty.json"
            empty.write_text("[]")
            with api.service(self.root, runtime.RUNTIME, compositions=empty) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.VIEWER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["3 / 4"])
                page.locator("#file").set_input_files(view)
                expect(page.locator("#message")).to_contain_text("未登记")
                expect(page.locator("article")).to_have_count(0)
                page.locator("#recipe").select_option("")
                expect(page.locator("article b")).to_have_text(["3 / 4"])
            browser.close()
        self.assertEqual(runtime.snapshot(self.root)[0], before)

    def test_reuse_fixture_selection_with_live_sp(self):
        view = self.root / "selection.json"
        with sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            with api.service(self.root) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["3 / 4", "2 / 4"])
                page.locator("#choose input").first.uncheck()
                expect(page.locator("article b")).to_have_text(["2 / 4"])
                with page.expect_download() as download:
                    page.locator("#save").click()
                download.value.save_as(view)
                page.close()
            sp, grid = self.prepare()
            for folder in ("a", "b"):
                sp(folder, "research-create", "layout", data=grid)
            before, _ = runtime.snapshot(self.root)
            with api.service(self.root, runtime.RUNTIME) as address:
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("#token").press("Enter")
                expect(page.locator("article b")).to_have_text(["0 / 4", "0 / 4"])
                page.locator("#file").set_input_files(view)
                expect(page.locator("h2")).to_have_text(["run-02"])
                expect(page.locator("article b")).to_have_text("0 / 4")
                expect(page.locator(".note")).to_contain_text("WEX-SP")
                page.locator("#all").click()
                expect(page.locator("article b")).to_have_text(["0 / 4", "0 / 4"])
            browser.close()
            self.assertEqual(runtime.snapshot(self.root)[0], before)

    def test_role_specific_controls_after_import(self):
        sp, grid = self.prepare()
        for folder in ("a", "b"):
            sp(folder, "research-create", "layout", data=grid)
        access = self.root / "access.json"
        progress = ["research-status", "progress"]
        one = dict(owner=progress + ["research-window"], viewer=progress, generation=1)
        two = dict(owner=progress + ["research-queue-status"], viewer=False, generation=1)
        access.write_text(json.dumps({"run-01": one, "run-02": two}))
        with api.service(self.root, runtime.RUNTIME, access) as address, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            page = browser.new_page()
            page.goto("http://" + address)
            page.locator("#token").fill(api.OWNER)
            page.locator("#token").press("Enter")
            first = page.locator("article").first
            second = page.locator("article").last
            expect(page.locator("article b")).to_have_text(["0 / 4", "0 / 4"])
            expect(first.locator("details")).to_be_visible()
            expect(first.locator(".queue")).to_be_hidden()
            expect(second.locator("details")).to_be_hidden()
            expect(second.locator(".queue")).to_be_visible()
            with page.expect_download() as download:
                page.locator("#save").click()
            view = self.root / "view.json"
            download.value.save_as(view)
            page.locator("#leave").click()
            page.locator("#token").fill(api.VIEWER)
            page.locator("#token").press("Enter")
            expect(first.locator("b")).to_have_text("0 / 4")
            page.locator("#file").set_input_files(view)
            expect(page.locator("#message")).to_contain_text("未获授权")
            expect(page.locator("article b")).to_have_text(["0 / 4"])
            expect(first.locator("details")).to_be_hidden()
            expect(first.locator(".queue")).to_be_hidden()
            one.update(viewer=progress + ["research-window"], generation=2)
            access.write_text(json.dumps({"run-01": one, "run-02": two}))
            first.locator(".row button").click()
            expect(first.locator("details")).to_be_visible()
            one.update(viewer=progress, generation=3)
            access.write_text(json.dumps({"run-01": one, "run-02": two}))
            first.locator(".row button").click()
            expect(first.locator("b")).to_have_text("0 / 4")
            expect(first.locator("details")).to_be_hidden()
            browser.close()

    def test_generation_change_between_queries(self):
        sp, grid = self.prepare()
        sp("a", "research-create", "layout", data=grid)
        sp("a", "research-queue-create", "demo", data=b'{"plans":["layout"],"budget":4}')
        access = self.root / "access.json"

        def rotate(generation):
            grant = dict(generation=generation, owner=True, viewer=True)
            access.write_text(json.dumps({"run-01": grant}))

        generation = 2**53
        rotate(generation)
        with api.service(self.root, runtime.RUNTIME, access) as address, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            page = browser.new_page()
            page.goto("http://" + address)
            page.locator("#token").fill(api.VIEWER)
            page.locator("main > form button").click()
            card = page.locator("article").first
            for detail in ["queue", "window"]:
                expect(card.locator("b")).to_have_text("0 / 4")
                generation += 1
                rotate(generation)
                if detail == "window":
                    card.locator("summary").click()
                with page.expect_response(lambda r: "/research-" in r.url) as pending:
                    card.locator("." + detail + " button").click()
                self.assertEqual(pending.value.status, 409)
                expect(card.locator("b")).to_be_empty()
                expect(card.locator(".note")).to_contain_text("已变化")
                card.locator(".row button").click()
            expect(card.locator("b")).to_have_text("0 / 4")
            card.locator(".queue button").click()
            expect(card.locator(".queue p")).to_contain_text("未阻塞")
            browser.close()

    def test_sp_reconnect(self):
        sp, grid = self.prepare()
        for folder in ("a", "b"):
            sp(folder, "research-create", "layout", data=grid)
        sp("a", "research-local-step", "layout", "128")
        sp("a", "research-queue-create", "demo", data=b'{"plans":["layout"],"budget":4}')
        before, _ = runtime.snapshot(self.root)
        with api.service(self.root, runtime.RUNTIME) as address, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            for _ in range(2):
                page = browser.new_page()
                page.goto("http://" + address)
                page.locator("#token").fill(api.OWNER)
                page.locator("main > form button").click()
                expect(page.locator("article b")).to_have_text(["3 / 4", "0 / 4"])
                expect(page.locator(".note").first).to_contain_text("WEX-SP")
                first = page.locator("article").first
                second = page.locator("article").last
                first.locator(".queue button").click()
                expect(first.locator(".queue p")).to_contain_text("未阻塞")
                second.locator(".queue button").click()
                expect(second.locator(".queue p")).to_contain_text("队列不可用")
                expect(second.locator("b")).to_have_text("0 / 4")
                first.locator("summary").click()
                first.locator(".window button").click()
                expect(first.locator(".result")).to_contain_text("本批已归档")
                first.locator(".window input").fill("3")
                expect(first.locator(".result")).to_be_empty()
                first.locator(".window button").click()
                expect(first.locator(".result")).to_contain_text("本批尚未提交")
                expect(first.locator(".archive")).to_have_text("尚未归档完")
                with page.expect_response("**/progress/run-01"):
                    page.locator("#refresh").click()
                expect(page.locator("article b")).to_have_text(["3 / 4", "0 / 4"])
                expect(first.locator(".queue p")).to_be_empty()
                page.close()
            browser.close()
        after, _ = runtime.snapshot(self.root)
        self.assertEqual(before, after)


if __name__ == "__main__":
    unittest.main()
