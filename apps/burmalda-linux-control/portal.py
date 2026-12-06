import os
import time
import uuid

from gi.repository import Gio, GLib, Gst, GstVideo

from marker import matches_frame

BUS = "org.freedesktop.portal.Desktop"
ROOT = "/org/freedesktop/portal/desktop"
SCREEN = "org.freedesktop.portal.ScreenCast"
REMOTE = "org.freedesktop.portal.RemoteDesktop"
SESSION = "org.freedesktop.portal.Session"
REQUEST = "org.freedesktop.portal.Request"
WINDOW = 2


def variant(signature, value):
    return GLib.Variant(signature, value)


class Capture:
    def __init__(self, challenge):
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        self.challenge = challenge
        self.session = None
        self.closed_signal = None
        self.pipeline = None
        self.fd = None
        self.timer = None
        self.verified_at = None

    def properties(self, interface):
        return self.bus.call_sync(
            BUS, ROOT, "org.freedesktop.DBus.Properties", "GetAll", variant("(s)", (interface,)),
            None, Gio.DBusCallFlags.NONE, 1000, None,
        ).unpack()[0]

    def probe(self):
        screen = self.properties(SCREEN)
        try:
            devices = self.properties(REMOTE).get("AvailableDeviceTypes", 0)
        except GLib.Error:
            devices = 0
        return screen.get("version", 0) >= 3 and bool(screen.get("AvailableSourceTypes", 0) & WINDOW), devices

    def request(self, method, signature, *args, options=None):
        token = "burmalda_" + uuid.uuid4().hex
        sender = self.bus.get_unique_name()[1:].replace(".", "_")
        path = f"{ROOT}/request/{sender}/{token}"
        loop = GLib.MainLoop()
        result = []

        def response(_connection, _sender, _path, _interface, _signal, parameters):
            result.extend(parameters.unpack())
            loop.quit()

        signal = self.bus.signal_subscribe(
            BUS, REQUEST, "Response", path, None, Gio.DBusSignalFlags.NONE, response,
        )
        timer = GLib.timeout_add_seconds(90, lambda: (loop.quit(), GLib.SOURCE_CONTINUE)[1])
        try:
            options = {**(options or {}), "handle_token": variant("s", token)}
            actual, = self.bus.call_sync(
                BUS, ROOT, SCREEN, method, variant(signature, (*args, options)), None,
                Gio.DBusCallFlags.NONE, 2500, None,
            ).unpack()
            if actual != path:
                raise ValueError("The portal returned an unexpected request path.")
            if not result:
                loop.run()
            if not result or result[0] != 0:
                self.bus.call(BUS, path, REQUEST, "Close", None, None, Gio.DBusCallFlags.NONE, 1000, None)
                raise ValueError("Window selection was cancelled or expired.")
            return result[1]
        finally:
            self.bus.signal_unsubscribe(signal)
            GLib.source_remove(timer)

    def start(self):
        self.session = self.request("CreateSession", "(a{sv})", options={
            "session_handle_token": variant("s", "burmalda_" + uuid.uuid4().hex),
        })["session_handle"]
        self.closed_signal = self.bus.signal_subscribe(
            BUS, SESSION, "Closed", self.session, None, Gio.DBusSignalFlags.NONE,
            lambda *_: self.close(),
        )
        self.request("SelectSources", "(oa{sv})", self.session, options={
            "types": variant("u", WINDOW), "multiple": variant("b", False), "cursor_mode": variant("u", 1),
        })
        result = self.request("Start", "(osa{sv})", self.session, "")
        streams = result["streams"]
        if len(streams) != 1 or streams[0][1].get("source_type") != WINDOW:
            raise ValueError("Select exactly one window in the system picker.")
        node, _ = streams[0]
        handle, fds = self.bus.call_with_unix_fd_list_sync(
            BUS, ROOT, SCREEN, "OpenPipeWireRemote", variant("(oa{sv})", (self.session, {})),
            variant_type("(h)"), Gio.DBusCallFlags.NONE, 2500, None, None,
        )
        self.fd = fds.get(handle.unpack()[0])
        self.pipeline = Gst.parse_launch(
            f"pipewiresrc fd={self.fd} path={node} ! videoconvert ! "
            "video/x-raw,format=BGRx,width=[72,1920],height=[12,1080] ! "
            "appsink name=frames max-buffers=1 drop=true sync=false"
        )
        if self.pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            raise ValueError("The PipeWire stream did not start.")
        self.timer = GLib.timeout_add(225, self.check_frame)

    def check_frame(self):
        bus = self.pipeline.get_bus()
        if bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS):
            self.verified_at = None
            self.timer = None
            self.close()
            return GLib.SOURCE_REMOVE
        sample = self.pipeline.get_by_name("frames").emit("try-pull-sample", 0)
        if sample is not None:
            self.verified_at = None
            video = GstVideo.VideoInfo.new_from_caps(sample.get_caps())
            buffer = sample.get_buffer()
            meta = GstVideo.buffer_get_video_meta(buffer)
            stride = meta.stride[0] if meta else video.stride[0]
            offset = meta.offset[0] if meta else video.offset[0]
            ok, mapped = buffer.map(Gst.MapFlags.READ)
            if ok:
                try:
                    if matches_frame(mapped.data, video.width, video.height, stride, offset, self.challenge):
                        self.verified_at = time.monotonic()
                finally:
                    buffer.unmap(mapped)
        return GLib.SOURCE_CONTINUE

    def verified(self):
        if self.session is None or self.pipeline is None or self.verified_at is None:
            return False
        if self.pipeline.get_bus().pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS):
            self.close()
            return False
        return time.monotonic() - self.verified_at < 2

    def close(self):
        self.verified_at = None
        if self.timer is not None:
            GLib.source_remove(self.timer)
            self.timer = None
        if self.pipeline is not None:
            self.pipeline.set_state(Gst.State.NULL)
            self.pipeline = None
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None
        if self.closed_signal is not None:
            self.bus.signal_unsubscribe(self.closed_signal)
            self.closed_signal = None
        if self.session is not None:
            self.bus.call(BUS, self.session, SESSION, "Close", None, None, Gio.DBusCallFlags.NONE, 1000, None)
            self.session = None


def variant_type(signature):
    return GLib.VariantType.new(signature)
