"""Exercise the fixture's real AT-SPI controls in an isolated Wayland session."""

import os
import select
from pathlib import Path
import subprocess
import sys
import time
from datetime import datetime, timedelta, timezone
from uuid import uuid4

APP = Path(__file__).resolve().parents[1] / "apps" / "burmalda-linux-control"
sys.path.insert(0, str(APP))
from marker import matches_frame, stripe


def check_marker():
    challenge = 0x815C9AD4
    width, height, stride, offset = 280, 24, 1136, 16
    pixels = bytearray(stride * height + offset)
    for y in range(5, 20):
        for index, (red, green, blue) in enumerate(stripe(challenge)):
            start = offset + y * stride + 4 * (3 + index * 14)
            pixels[start:start + 56] = bytes((blue, green, red, 0)) * 14
    assert matches_frame(pixels, width, height, stride, offset, challenge)
    assert not matches_frame(pixels, width, height, stride, offset, challenge ^ 1)
    assert not matches_frame(pixels[:stride], width, height, stride, offset, challenge)


def check_controls():
    from companion import Atspi, NOTE, SAVE, PracticeAccess, Rejected

    Atspi.init()
    Atspi.set_timeout(350, 350)
    challenge = 0x21DEA515
    fixture = subprocess.Popen([
        sys.executable, "-B", str(APP / "companion.py"), "--fixture", str(challenge), str(os.getpid()),
    ])
    try:
        access = PracticeAccess(fixture.pid, f"Adlamrub Practice Form {challenge:08X}")
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            if fixture.poll() is not None:
                raise RuntimeError("The fixture exited before exposing its window")
            try:
                window = access.window()
                controls = access.controls(window)
                if NOTE in controls and SAVE in controls:
                    break
            except Rejected:
                pass
            time.sleep(0.15)
        else:
            raise AssertionError("The fixture controls did not become accessible")
        check_native_gate(fixture, access)
        controls = access.controls(access.window())
        before = controls[NOTE]
        assert before[1] == ""
        assert Atspi.EditableText.set_text_contents(before[2], "Wayland fixture note")
        updated_window = access.window()
        assert updated_window == window
        current = access.controls(updated_window)
        assert current[NOTE][0] == before[0] and current[NOTE][1] == "Wayland fixture note"
        assert Atspi.Action.do_action(current[SAVE][2], 0)
        print("Verified real Wayland fixture controls, text replacement and button activation through AT-SPI.")
    finally:
        if fixture.poll() is None:
            fixture.terminate()
            fixture.wait(timeout=5)


def check_native_gate(fixture, access):
    from companion import Atspi, Companion, NOTE, SAVE, PracticeAccess, Rejected, children

    class FrameGate:
        active = True

        def verified(self):
            return self.active

        def close(self):
            self.active = False

    companion = Companion()
    companion.target = str(uuid4())
    companion.capture = FrameGate()
    companion.process = fixture
    companion.access = access
    companion.deadline = time.monotonic() + 30
    read_pipe, write_pipe = os.pipe()
    companion.backend_pipe = select.poll()
    companion.backend_pipe.register(read_pipe, select.POLLHUP)

    def readback(expected, subject=access):
        window = subject.window()
        assert subject.controls(window)[NOTE][1] == expected
        pending = [window]
        while pending:
            node = pending.pop()
            if node and node.get_name() == "No note saved":
                return
            if node:
                pending.extend(children(node, 16))
        raise AssertionError("The independent native save status changed")

    def open_session():
        session = str(uuid4())
        companion.handle({"op": "open", "session": {
            "id": session, "status": "active", "target": {**companion.selection(), "simulated": False},
            "expires_at": (datetime.now(timezone.utc) + timedelta(seconds=20)).isoformat(),
        }})
        return session

    def proposal(session, *, click=False):
        observed = companion.handle({"op": "observe", "control_id": session})
        label = SAVE if click else NOTE
        field, = [item for item in observed["elements"] if item["label"] == label]
        action = {"kind": "click"} if click else {"kind": "type_text", "text": "Blocked Linux input"}
        return {"op": "execute", "control_id": session, "expires_at_ms": time.time_ns() // 1_000_000 + 10_000,
                "proposal": {"snapshot_id": observed["snapshot_id"], "element_id": field["id"],
                             "input": action}}

    def reject(request, code):
        try:
            companion.handle(request)
        except Rejected as error:
            assert error.problem["code"] == code, error.problem
        else:
            raise AssertionError("A rejected native action was applied")

    try:
        session = open_session()
        old = proposal(session)
        proposal(session)
        reject(old, "control_target_stale")
        readback("")

        changed = proposal(session)
        field = access.controls(access.window())[NOTE][2]
        assert Atspi.EditableText.set_text_contents(field, "Changed by the fixture operator")
        reject(changed, "control_target_stale")
        readback("Changed by the fixture operator")
        assert Atspi.EditableText.set_text_contents(field, "")

        previous_window = proposal(session)
        other_challenge = 0x630F1AC5
        other_fixture = subprocess.Popen([
            sys.executable, "-B", str(APP / "companion.py"), "--fixture",
            str(other_challenge), str(os.getpid()),
        ])
        try:
            other_access = PracticeAccess(other_fixture.pid, f"Adlamrub Practice Form {other_challenge:08X}")
            for _ in range(40):
                try:
                    other_access.window()
                    break
                except Rejected:
                    time.sleep(0.1)
            companion.access = other_access
            reject(previous_window, "control_target_stale")
            readback("", other_access)
            readback("")
        finally:
            companion.access = access
            other_fixture.terminate()
            other_fixture.wait(timeout=5)

        pending = proposal(session)
        companion.capture.active = False
        reject(pending, "control_target_stale")
        readback("")
        companion.capture.active = True

        stopped = proposal(session, click=True)
        companion.handle({"op": "stop", "control_id": session})
        reject(stopped, "control_closed")
        readback("")

        session = open_session()
        disconnected = proposal(session)
        os.close(write_pipe)
        write_pipe = None
        reject(disconnected, "control_closed")
        readback("")

        capture = companion.capture
        companion.stop_sharing()
        assert not capture.active and companion.handle({"op": "targets"}) == []
        assert fixture.poll() is None
        readback("")
        print("Real AT-SPI read-back stayed unchanged after stale snapshot, changed value, changed window, "
              "capture gate closure, Stop before a tap, and pipe disconnect.")
    finally:
        os.close(read_pipe)
        if write_pipe is not None:
            os.close(write_pipe)


if __name__ == "__main__":
    check_marker()
    if "--marker-only" not in sys.argv:
        check_controls()
