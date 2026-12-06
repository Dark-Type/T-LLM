"""A GNOME Wayland companion for the local Adlamrub practice fixture."""

import datetime
import json
import os
from pathlib import Path
import secrets
import select
import subprocess
import sys
import time
import unicodedata
import uuid

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Atspi", "2.0")
gi.require_version("Gst", "1.0")
gi.require_version("GstVideo", "1.0")
gi.require_foreign("cairo")
from gi.repository import Atspi, Gio, GLib, Gst, Gtk

from marker import stripe
from portal import Capture

TITLE = "Adlamrub Practice Form"
NOTE = "Practice note"
SAVE = "Save practice note"
MAX_MESSAGE = 8192


def fixture(challenge, parent):
    app = Gtk.Application(application_id="com.adlamrub.practiceform", flags=Gio.ApplicationFlags.NON_UNIQUE)

    def activate(application):
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        for side in ("top", "bottom", "start", "end"):
            getattr(box, f"set_margin_{side}")(20)
        marker = Gtk.DrawingArea(content_width=252, content_height=16)
        colors = stripe(challenge)
        pulse = [False]

        def paint(_area, context, _width, _height):
            for i, color in enumerate(colors):
                context.set_source_rgb(*(component / 255 for component in color))
                context.rectangle(i * 14, 0, 14, 12)
                context.fill()
            context.set_source_rgb(*((1, 1, 1) if pulse[0] else (0, 0, 0)))
            context.rectangle(0, 12, 10, 4)
            context.fill()

        def tick():
            if os.getppid() != parent:
                application.quit()
                return GLib.SOURCE_REMOVE
            pulse[0] = not pulse[0]
            marker.queue_draw()
            return GLib.SOURCE_CONTINUE

        marker.set_draw_func(paint)
        GLib.timeout_add(300, tick)
        entry = Gtk.Entry(visibility=True)
        entry.update_property([Gtk.AccessibleProperty.LABEL], [NOTE])
        save = Gtk.Button(label=SAVE)
        status = Gtk.Label(label="No note saved")
        save.connect("clicked", lambda *_: status.set_text("Practice note saved" if entry.get_text() else "No note to save"))
        replace = Gtk.Button(label="Replace practice window")
        for widget in (marker, Gtk.Label(label=NOTE, xalign=0), entry, save, status, replace):
            box.append(widget)
        window = Gtk.ApplicationWindow(
            application=application, title=f"{TITLE} {challenge:08X}", default_width=380, resizable=False,
        )

        def replace_window(_button):
            replacement = Gtk.ApplicationWindow(
                application=application, title=f"{TITLE} {challenge:08X} (replaced)",
                default_width=380, resizable=False,
            )
            replace.set_sensitive(False)
            window.set_child(None)
            replacement.set_child(box)
            replacement.present()
            window.close()

        replace.connect("clicked", replace_window)
        window.set_child(box)
        window.present()

    app.connect("activate", activate)
    return app.run([])


class Rejected(Exception):
    def __init__(self, code, message):
        self.problem = {"code": code, "message": message}


def stale():
    return Rejected("control_target_stale", "The practice window or observed control changed.")


def closed():
    return Rejected("control_closed", "The practice window session has stopped or expired.")


def children(accessible, limit):
    accessible.clear_cache()
    return [accessible.get_child_at_index(i) for i in range(min(accessible.get_child_count(), limit))]


class PracticeAccess:
    def __init__(self, pid, title):
        self.pid = pid
        self.title = title

    def window(self):
        desktop = Atspi.get_desktop(0)
        apps = [app for app in children(desktop, 128) if app and app.get_process_id() == self.pid]
        if len(apps) != 1:
            raise stale()
        windows = children(apps[0], 2)
        if len(windows) != 1 or not windows[0]:
            raise stale()
        window = windows[0]
        window.clear_cache()
        state = window.get_state_set()
        if (window.get_name() != self.title or window.get_process_id() != self.pid or window.get_role() != Atspi.Role.FRAME
                or not state.contains(Atspi.StateType.SHOWING) or state.contains(Atspi.StateType.ICONIFIED)):
            raise stale()
        return window

    def controls(self, window):
        remaining = [window]
        controls = {}
        for _ in range(40):
            if not remaining:
                break
            element = remaining.pop()
            if not element:
                continue
            element.clear_cache()
            label = element.get_name()
            role = element.get_role()
            if label in (NOTE, SAVE) and role in (Atspi.Role.TEXT, Atspi.Role.ENTRY, Atspi.Role.PUSH_BUTTON):
                if label in controls or element.get_process_id() != self.pid:
                    raise stale()
                state = element.get_state_set()
                if state.contains(Atspi.StateType.SENSITIVE) and state.contains(Atspi.StateType.SHOWING):
                    if label == NOTE and role in (Atspi.Role.TEXT, Atspi.Role.ENTRY) and state.contains(Atspi.StateType.EDITABLE):
                        editable = element.get_editable_text_iface()
                        field = element.get_text_iface()
                        if editable and field:
                            length = Atspi.Text.get_character_count(field)
                            if 0 <= length <= 512:
                                value = Atspi.Text.get_text(field, 0, length) if length else ""
                                if len(value.encode()) <= 512:
                                    controls[label] = (element, value, editable, "type_text")
                    elif label == SAVE and role == Atspi.Role.PUSH_BUTTON:
                        action = element.get_action_iface()
                        if (action and Atspi.Action.get_n_actions(action) == 1
                                and Atspi.Action.get_action_name(action, 0) in ("click", "activate", "press")):
                            controls[label] = (element, None, action, "click")
            remaining.extend(reversed(children(element, 16)))
        return controls


class Companion:
    def __init__(self):
        self.app = Gtk.Application(application_id="com.adlamrub.waylandcontrol", flags=Gio.ApplicationFlags.NON_UNIQUE)
        self.app.connect("activate", self.activate)
        self.buffer = bytearray()
        self.device = str(uuid.uuid4())
        self.target = None
        self.capture = None
        self.process = None
        self.access = None
        self.session = None
        self.snapshot = None
        self.selecting = False
        self.pending = False
        self.backend_pipe = select.poll()
        self.backend_pipe.register(0, select.POLLHUP | select.POLLERR | select.POLLNVAL)

    def activate(self, application):
        self.status = Gtk.Label(label="Choose the practice window to enable the Adlamrub demo.", wrap=True)
        choose = Gtk.Button(label="Choose practice window")
        choose.connect("clicked", self.choose)
        stop = Gtk.Button(label="Stop sharing")
        stop.connect("clicked", lambda *_: self.stop_sharing())
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        for widget in (choose, stop, self.status):
            box.append(widget)
        window = Gtk.ApplicationWindow(application=application, title="Adlamrub Wayland Control", default_width=480)
        window.set_child(box)
        window.present()
        GLib.io_add_watch(0, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, self.read)
        GLib.timeout_add(400, self.refresh)

    def choose(self, _button):
        if self.selecting:
            return
        self.stop_sharing()
        self.close_fixture()
        self.selecting = True
        capture = None
        try:
            challenge = secrets.randbits(32)
            capture = Capture(challenge)
            supported, devices = capture.probe()
            if not supported:
                self.status.set_text("This compositor does not expose verified window capture.")
                return
            self.capture = capture
            self.process = subprocess.Popen([
                sys.executable, str(Path(__file__).resolve()), "--fixture", str(challenge), str(os.getpid()),
            ], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
            self.access = PracticeAccess(self.process.pid, f"{TITLE} {challenge:08X}")
            if not self.wait_for_fixture(capture):
                if self.capture is capture:
                    self.stop_sharing("The practice window did not become accessible.")
                return
            native = ", ".join(label for mask, label in ((1, "keyboard"), (2, "pointer")) if devices & mask) or "none"
            self.status.set_text(f"Select {self.access.title}. Portal devices: {native}. Input uses accessible controls.")
            capture.start()
            if self.capture is capture:
                self.target = str(uuid.uuid4())
                self.deadline = time.monotonic() + 120
        except (GLib.Error, ValueError, KeyError, TypeError, OSError):
            self.stop_sharing("Window capture was unavailable. Choose the practice window again.")
        finally:
            self.selecting = False
            if capture is not None and self.capture is not capture:
                capture.close()

    def wait_for_fixture(self, capture):
        loop = GLib.MainLoop()
        deadline = time.monotonic() + 6
        visible = False

        def check():
            nonlocal visible
            if self.capture is capture and self.process.poll() is None and time.monotonic() < deadline:
                try:
                    self.access.window()
                    visible = True
                except (Rejected, GLib.Error):
                    return GLib.SOURCE_CONTINUE
            loop.quit()
            return GLib.SOURCE_REMOVE

        GLib.timeout_add(150, check)
        loop.run()
        return visible

    def refresh(self):
        if self.target:
            if time.monotonic() >= self.deadline or self.process.poll() is not None or self.capture.session is None:
                self.stop_sharing()
            elif self.capture.verified():
                self.status.set_text("Practice window verified. Refresh the target list in Adlamrub.")
            else:
                self.status.set_text("Waiting for a fresh frame from the selected practice window.")
        return GLib.SOURCE_CONTINUE

    def stop_sharing(self, message="Sharing is stopped."):
        self.target = self.session = self.snapshot = self.access = None
        capture, self.capture = self.capture, None
        if capture is not None:
            capture.close()
        if hasattr(self, "status"):
            self.status.set_text(message)

    def close_fixture(self):
        if self.process is not None:
            if self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=0.3)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait()
            self.process = None

    def selection(self):
        return {"device_id": self.device, "target_id": self.target}

    def ready(self):
        return (self.target and self.process.poll() is None and time.monotonic() < self.deadline
                and self.capture.verified())

    def read(self, _fd, condition):
        if condition & (GLib.IO_HUP | GLib.IO_ERR):
            self.stop_sharing()
            self.app.quit()
            return GLib.SOURCE_REMOVE
        chunk = os.read(0, MAX_MESSAGE)
        if not chunk:
            self.app.quit()
            return GLib.SOURCE_REMOVE
        self.buffer.extend(chunk)
        end = self.buffer.find(b"\n")
        if (end < 0 and len(self.buffer) >= MAX_MESSAGE) or end >= MAX_MESSAGE or 0 <= end < len(self.buffer) - 1:
            self.app.quit()
            return GLib.SOURCE_REMOVE
        if end >= 0:
            if self.pending:
                self.stop_sharing()
                self.app.quit()
                return GLib.SOURCE_REMOVE
            data = bytes(self.buffer)
            self.buffer.clear()
            self.pending = True
            # Service queued UI and portal revocation events before dispatch.
            GLib.idle_add(self.respond, data)
        return GLib.SOURCE_CONTINUE

    def respond(self, data):
        try:
            response = {"value": self.handle(json.loads(data))}
        except Rejected as error:
            response = {"error": error.problem}
        except (ValueError, KeyError, TypeError, AttributeError, GLib.Error):
            response = {"error": {"code": "control_device_unavailable",
                                  "message": "The accessibility operation could not be confirmed."}}
        self.pending = False
        print(json.dumps(response), flush=True)
        return GLib.SOURCE_REMOVE

    def handle(self, request):
        operation = request["op"]
        if operation == "targets":
            if not self.ready():
                return []
            try:
                self.access.window()
            except Rejected:
                return []
            return [{**self.selection(), "window_label": self.access.title,
                     "device_label": "This GNOME desktop", "simulated": False}]
        if operation == "stop":
            if self.session and self.session[0] == request["control_id"]:
                self.session = self.snapshot = None
            return None
        if not self.ready():
            raise stale()
        if operation == "open":
            session = request["session"]
            target = session["target"]
            remaining = datetime.datetime.fromisoformat(session["expires_at"]).timestamp() - time.time()
            if (session["status"] != "active" or target["simulated"] or remaining <= 0
                    or any(target[key] != value for key, value in self.selection().items())
                    or self.session is not None and time.monotonic() < self.session[1]):
                raise closed()
            self.access.window()
            self.session = (session["id"], min(self.deadline, time.monotonic() + min(remaining, 120)))
            self.snapshot = None
            return None
        if not self.session or self.session[0] != request["control_id"] or time.monotonic() >= self.session[1]:
            raise closed()
        previous, self.snapshot = self.snapshot, None
        window = self.access.window()
        if operation == "observe":
            controls = self.access.controls(window)
            snapshot = str(uuid.uuid4())
            ids = {str(uuid.uuid4()): label for label in controls}
            self.snapshot = (snapshot, window, ids, controls)
            return {"snapshot_id": snapshot, "selection": self.selection(), "elements": [
                {"id": id_, "label": label, "value": controls[label][1],
                 "role": "text_field" if label == NOTE else "button", "supported_inputs": [controls[label][3]]}
                for id_, label in ids.items()
            ]}
        if operation != "execute":
            raise stale()
        self.execute(request, window, previous)
        return None

    def execute(self, request, window, snapshot):
        proposal = request["proposal"]
        if not snapshot or proposal["snapshot_id"] != snapshot[0] or window != snapshot[1]:
            raise stale()
        label = snapshot[2].get(proposal["element_id"])
        prior = snapshot[3].get(label)
        if prior is None or prior[3] != proposal["input"]["kind"]:
            raise stale()
        text = proposal["input"].get("text")
        if prior[3] == "type_text":
            if (not isinstance(text, str) or not 1 <= len(text.encode()) <= 512
                    or any(unicodedata.category(char) == "Cc" for char in text)):
                raise Rejected("invalid_tool_arguments", "Supply one short line of practice text.")
        elif text is not None:
            raise stale()
        live = self.access.window()
        current = self.access.controls(live).get(label)
        if live != window or current is None or current[:2] != prior[:2] or current[3] != prior[3]:
            raise stale()
        now = time.time() * 1000
        if (not self.ready() or self.backend_pipe.poll(0) or time.monotonic() >= self.session[1]
                or not now < request["expires_at_ms"] <= now + 30_000):
            raise closed()
        action = current[2]
        applied = (Atspi.EditableText.set_text_contents(action, text)
                   if current[3] == "type_text" else Atspi.Action.do_action(action, 0))
        if not applied:
            raise Rejected("control_device_unavailable", "AT-SPI did not confirm the action. Observe again.")


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--fixture":
        raise SystemExit(fixture(int(sys.argv[2]), int(sys.argv[3])))
    if os.environ.get("XDG_SESSION_TYPE") != "wayland" or "GNOME" not in os.environ.get("XDG_CURRENT_DESKTOP", "").split(":"):
        raise SystemExit("The practice companion requires a GNOME Wayland session.")
    Gst.init(None)
    Atspi.init()
    Atspi.set_timeout(350, 350)
    companion = Companion()
    try:
        companion.app.run([])
    finally:
        companion.stop_sharing()
        companion.close_fixture()
