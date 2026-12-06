package com.adlamrub.course

import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import java.time.Instant
import java.util.UUID
import kotlin.math.abs

internal const val CONTROL_MS = 120_000L

internal data class FrameProof(val width: Int, val height: Int, val verifiedAt: Long)

internal class SharedCapture(val challenge: Long) {
    val id = UUID.randomUUID().toString()
    val deadline = SystemClock.elapsedRealtime() + CONTROL_MS
    @Volatile var proof: FrameProof? = null
    @Volatile var status = "Waiting for a frame from the practice app."

    fun matches(window: PracticeWindow): Boolean {
        val frame = proof ?: return false
        val now = SystemClock.elapsedRealtime()
        return now < deadline && now - frame.verifiedAt < 2_000 &&
            abs(frame.width - window.bounds.width()) <= 16 &&
            abs(frame.height - window.bounds.height()) <= 16
    }
}

internal class Rejected(val code: String, message: String) : Exception(message)

internal object CourseControl {
    private val device = UUID.randomUUID().toString()
    var access: PracticeAccess? = null
    var challenge: Long? = null
    var capture: SharedCapture? = null
        set(value) {
            field = value
            revokeRun()
        }
    private var session: Session? = null

    private data class Session(val id: String, val deadline: Long, val target: String, var snapshot: Snapshot? = null)

    private data class Snapshot(
        val id: String,
        val root: android.view.accessibility.AccessibilityNodeInfo,
        val controls: Map<String, PracticeControl>
    )

    fun revokeRun() {
        session = null
    }

    fun handle(request: JSONObject, peerIsLive: () -> Boolean): Any {
        if (!peerIsLive()) throw closed()
        val operation = request.getString("op")
        if (operation == "stop") {
            if (session?.id == request.getString("control_id")) revokeRun()
            return JSONObject.NULL
        }
        val source = capture
        val native = access
        val window = native?.practiceWindow()
        if (source == null || native == null || window == null || !source.matches(window)) {
            if (operation == "targets") return JSONArray()
            throw stale()
        }
        val selection = JSONObject().put("device_id", device).put("target_id", source.id)
        if (operation == "targets") {
            return JSONArray().put(selection.put("device_label", "Android course device")
                .put("window_label", WINDOW_LABEL).put("simulated", false))
        }
        val now = SystemClock.elapsedRealtime()
        if (operation == "open") {
            val binding = request.getJSONObject("session")
            val target = binding.getJSONObject("target")
            val remaining = Instant.parse(binding.getString("expires_at")).toEpochMilli() - System.currentTimeMillis()
            if (target.getString("device_id") != device || target.getString("target_id") != source.id ||
                target.getBoolean("simulated") || binding.getString("status") != "active" ||
                remaining <= 0 || (session?.deadline ?: 0) > now) throw closed()
            val id = UUID.fromString(binding.getString("id")).toString()
            session = Session(id, minOf(source.deadline, now + minOf(CONTROL_MS, remaining)), source.id)
            return JSONObject.NULL
        }
        val active = session ?: throw closed()
        if (active.id != request.getString("control_id") || active.target != source.id || now >= active.deadline) throw closed()
        val previous = active.snapshot
        active.snapshot = null
        if (operation == "observe") {
            val controls = native.controls(window)
            val observed = Snapshot(UUID.randomUUID().toString(), window.root, controls.associateBy {
                UUID.randomUUID().toString()
            })
            active.snapshot = observed
            return JSONObject().put("snapshot_id", observed.id).put("selection", selection)
                .put("elements", JSONArray(observed.controls.map { (id, element) -> element.wire(id) }))
        }
        if (operation != "execute") throw stale()
        val proposal = request.getJSONObject("proposal")
        val input = proposal.getJSONObject("input")
        if (previous == null || previous.id != proposal.getString("snapshot_id") || window.root != previous.root) throw stale()
        val old = previous.controls[proposal.getString("element_id")] ?: throw stale()
        if (old.kind == null || input.getString("kind") != old.kind) throw stale()
        val text = when (old.kind) {
            "type_text" -> input.getString("text").also {
                if (it.toByteArray(Charsets.UTF_8).size !in 1..512 || it.any { char -> char.isISOControl() }) {
                    throw Rejected("invalid_tool_arguments", "Supply one short line of practice text.")
                }
            }
            else -> {
                if (input.has("text")) throw stale()
                null
            }
        }
        val liveWindow = native.practiceWindow() ?: throw stale()
        if (liveWindow != window) throw stale()
        val live = native.controls(liveWindow).singleOrNull { it.sameControl(old) } ?: throw stale()
        val approvalDeadline = request.getLong("expires_at_ms")
        val wallNow = System.currentTimeMillis()
        if (approvalDeadline <= wallNow || approvalDeadline > wallNow + 30_000 ||
            !peerIsLive() || SystemClock.elapsedRealtime() >= active.deadline ||
            capture !== source || access !== native || session !== active || !source.matches(liveWindow)) throw closed()
        if (!live.apply(text)) throw Rejected("control_device_unavailable", "Android did not confirm the input.")
        return JSONObject.NULL
    }
}

private fun stale() = Rejected("control_target_stale", "The captured practice window or observed control changed.")
private fun closed() = Rejected("control_closed", "The practice window session has stopped or expired.")
