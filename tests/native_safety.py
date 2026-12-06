"""Exercise review and revocation through the owner API with a real practice fixture."""

import json
import re
import secrets
import subprocess
from xml.etree import ElementTree

from channels_smoke import wait_for

PREFIX = "Practice fixture safety check "
SENTINEL = "Blocked fixture action"
ZERO = "Computer-use run ended without applying input."
ANDROID_SERVICE = "com.adlamrub.course/com.adlamrub.course.PracticeAccess"


def reply(messages, confirmed):
    case = messages[1]["content"].removeprefix(PREFIX)
    results = {item["tool_call_id"]: json.loads(item["content"])
               for item in messages if item["role"] == "tool"}
    last = messages[-1].get("tool_call_id")

    def call(id_, name, args):
        return {"choices": [{"finish_reason": "tool_calls", "message": {
            "content": None, "tool_calls": [{
                "id": id_, "type": "function", "function": {"name": name, "arguments": json.dumps(args)},
            }],
        }}]}

    def observe(id_):
        return call(id_, "computer_observe", {})

    def propose(snapshot):
        field, = [element for element in snapshot["elements"] if element["role"] == "text_field"]
        assert field["value"] == ""
        return call("blocked-input", "computer_propose", {
            "snapshot_id": snapshot["snapshot_id"], "element_id": field["id"],
            "input": {"kind": "type_text", "text": SENTINEL},
        })

    def readback(id_):
        controls = results[id_]["value"]["elements"]
        field, = [element for element in controls if element["role"] == "text_field"]
        assert field["value"] == "", field
        for label in controls:
            if label["role"] == "label" and label["label"] == "Save status":
                assert label["value"] == "No note saved", label

    if last is None:
        return observe("initial")
    if last == "initial":
        if case == "readback":
            readback(last)
        elif case == "stale":
            return observe("replacement")
        else:
            return propose(results["initial"]["value"])
    elif last == "replacement":
        assert results["replacement"]["value"]["snapshot_id"] != results["initial"]["value"]["snapshot_id"]
        return propose(results["initial"]["value"])
    elif last == "blocked-input":
        result = results[last]
        errors = {
            "deny": {"approval_denied"},
            "stale": {"control_target_stale"},
            "window": {"control_target_stale", "control_closed"},
            "revoke": {"control_target_stale", "control_closed"},
        }
        assert not result["ok"] and result["error"]["code"] in errors[case], result
        if case in {"deny", "stale"}:
            return observe("check-unchanged")
    elif last == "check-unchanged":
        readback(last)
    else:
        raise AssertionError(f"Unexpected safety test tool {last}")
    confirmed.add(case)
    return {"choices": [{"finish_reason": "stop", "message": {"content": "Safety fixture check finished."}}]}


def run_safety_checks(api, target, confirmed, *, android=None, desktop_owner_loss=None):
    session = api("/sessions", {"title": "Native computer-use safety"}, {
        "Idempotency-Key": secrets.token_hex(16),
    }, expected=201)
    selection = {key: target[key] for key in ("device_id", "target_id")}

    def start(case):
        wait_for(lambda: target in api("/control/targets"), "practice target is available")
        proof = {"X-Adlamrub-Control-Token": secrets.token_hex(32)}
        result = api(f"/sessions/{session['id']}/computer-runs", {
            "input": PREFIX + case, "channel": "api", "selection": selection,
        }, {**proof, "Idempotency-Key": secrets.token_hex(16)}, expected=202)
        run = result["run"]["id"]
        return run, proof

    def terminal(run):
        def done():
            state = api(f"/runs/{run}")
            return state if state["status"] in {"succeeded", "failed", "cancelled"} else None

        return wait_for(done, "terminal safety run")

    def unchanged(run, case):
        output = terminal(run)
        assert output["status"] == "succeeded" and output["output"] == ZERO, output
        assert case in confirmed, case

    def approval(run, proof):
        route = f"/runs/{run}/approvals"

        def pending():
            return next((item for item in api(route, headers=proof) if item["status"] == "pending"), None)

        item = wait_for(pending, "exact safety fixture review")
        assert item["action"]["kind"] == "computer_input"
        assert item["action"]["target"] == target
        assert item["action"]["element"]["label"] == "Practice note"
        assert item["action"]["proposal"]["input"] == {"kind": "type_text", "text": SENTINEL}
        return route + "/" + item["id"]

    run, proof = start("deny")
    api(approval(run, proof), {"decision": "deny"}, proof)
    unchanged(run, "deny")
    print("Denied approval produced zero input. Native field read-back was unchanged.", flush=True)

    run, proof = start("stale")
    unchanged(run, "stale")
    assert not api(f"/runs/{run}/approvals", headers=proof)
    print("Replaced snapshot produced zero input. Native field read-back was unchanged.", flush=True)

    run, proof = start("stop")
    decision = approval(run, proof)
    assert api(f"/runs/{run}/control/stop", {})["status"] == "stopped"
    api(decision, {"decision": "approve"}, proof, expected=409)
    assert terminal(run)["status"] == "cancelled"
    unchanged(start("readback")[0], "readback")
    print("Stop rejected the outstanding approval. A fresh native read-back was unchanged.", flush=True)

    if android is None:
        if desktop_owner_loss is not None:
            run, proof = start(desktop_owner_loss)
            decision = approval(run, proof)
            message = ("On GNOME, choose Replace practice window in the fixture. "
                       "On macOS or Windows, minimize the fixture."
                       if desktop_owner_loss == "window"
                       else "Revoke the app's Accessibility or capture permission in the system UI. Leave the fixture open.")
            print(message, flush=True)
            wait_for(lambda: target not in api("/control/targets"), "desktop target is unavailable", timeout=20)
            api(decision, {"decision": "approve"}, proof)
            unchanged(run, desktop_owner_loss)
            witness = input("Check the fixture. Enter empty if the note is still empty: ")
            assert witness.strip() == "empty", "The fixture read-back was not confirmed"
            print(f"Desktop {desktop_owner_loss} rejected the approved action and the operator confirmed zero input.", flush=True)
        return
    run, proof = start("window")
    decision = approval(run, proof)
    android.focus("Adlamrub Course Control")
    wait_for(lambda: target not in api("/control/targets"), "practice window is no longer active")
    api(decision, {"decision": "approve"}, proof)
    unchanged(run, "window")
    android.focus("Adlamrub Practice Form")
    unchanged(start("readback")[0], "readback")
    print("Changed active window rejected the approved action. Native field read-back was unchanged.", flush=True)

    run, proof = start("revoke")
    decision = approval(run, proof)
    android.revoke_accessibility()
    wait_for(lambda: target not in api("/control/targets"), "Android Accessibility permission revoked")
    api(decision, {"decision": "approve"}, proof)
    unchanged(run, "revoke")
    android.check_fixture()
    print("Revoked Android Accessibility permission blocked the approved action. Independent fixture UI was unchanged.", flush=True)


class AndroidWitness:
    """System-level witness for the disposable emulator only."""

    def __init__(self, adb, serial):
        self.command = [adb, "-s", serial, "shell"]

    def shell(self, *command):
        return subprocess.check_output(self.command + list(command), text=True, timeout=10).strip()

    def focus(self, title):
        windows = self.shell("dumpsys", "accessibility")
        pattern = (r"A11yWindow\[AccessibilityWindowInfo\[title=" + re.escape(title)
                   + r", displayId=0,[^\n]*?bounds=Rect\((\d+),\s*(\d+)\s*-\s*(\d+),\s*(\d+)\)")
        match = re.search(pattern, windows)
        assert match, "Use split screen with the practice form and course companion both visible"
        left, top, right, bottom = map(int, match.groups())
        assert right - left >= 200 and bottom - top >= 160
        self.shell("input", "tap", str(left + 20), str(top + 110))

    def revoke_accessibility(self):
        setting = "enabled_accessibility_services"
        enabled = self.shell("settings", "get", "secure", setting).split(":")
        assert ANDROID_SERVICE in enabled
        others = [service for service in enabled if service != ANDROID_SERVICE]
        if others:
            self.shell("settings", "put", "secure", setting, ":".join(others))
        else:
            self.shell("settings", "delete", "secure", setting)
        assert ANDROID_SERVICE not in self.shell("settings", "get", "secure", setting).split(":")

    def check_fixture(self):
        path = "/data/local/tmp/adlamrub-safety.xml"
        self.shell("uiautomator", "dump", path)
        try:
            root = ElementTree.fromstring(self.shell("cat", path))
        finally:
            self.shell("rm", path)
        nodes = {node.get("resource-id"): node.get("text") for node in root.iter("node")}
        assert nodes["com.adlamrub.androidfixture:id/practice_note"] in {"", "Practice note"}
        assert nodes["com.adlamrub.androidfixture:id/practice_status"] == "No note saved"
