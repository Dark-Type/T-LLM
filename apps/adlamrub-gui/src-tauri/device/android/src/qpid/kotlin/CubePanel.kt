package com.adlamrub.device

import android.app.Activity
import android.app.AlertDialog
import android.os.Build
import kotlinx.coroutines.*
import solid.qpid.Qpid
import solid.qpid.QpidConfiguration
import solid.qpid.model.NearbyDoor
import solid.qpid.model.NearbyKnot
import solid.qpid.model.NearbyPhysicalDeviceKind
import java.net.URI

class CubePanel(private val activity: Activity) {
    val available = Build.VERSION.SDK_INT >= 31
    private var dialog: AlertDialog? = null
    private var work: Job? = null

    fun open() {
        if (dialog != null) return
        // Directory discovery is BLE-only. A reserved hostname prevents accidental registration.
        val config = QpidConfiguration(URI("https://ble-discovery.invalid").toURL())
        discover(Qpid(activity, config))
    }

    private fun discover(sdk: Qpid) {
        progress("Finding nearby CubeTouch devices…")
        work = CoroutineScope(Dispatchers.Main).launch {
            try {
                val devices = withTimeout(20_000) { sdk.nearbyKnots(timeoutMillis = 4000) }.flatMap { knot ->
                    knot.doors.filter { it.deviceKind == NearbyPhysicalDeviceKind.CUBE_TOUCH }
                        .map { Candidate(knot, it) }
                }
                result(if (devices.isEmpty()) "No CubeTouch devices found."
                    else devices.joinToString("\n\n") { it.label })
            } catch (error: TimeoutCancellationException) { result("The search expired. Scan again.") }
            catch (error: CancellationException) { throw error }
            catch (_: Exception) { result("CubeTouch discovery failed. Check Bluetooth and KNOT availability.") }
        }
    }

    private fun progress(message: String) = show(AlertDialog.Builder(activity).setTitle("CubeTouch").setMessage(message).setNegativeButton("Close", null).create())
    private fun result(message: String) {
        work = null
        show(AlertDialog.Builder(activity).setTitle("CubeTouch").setMessage(message).setPositiveButton("Close", null).create())
    }

    private fun show(next: AlertDialog) {
        dialog?.setOnDismissListener(null)
        dialog?.dismiss()
        dialog = next
        next.setOnDismissListener { if (dialog === next) close() }
        next.show()
    }

    fun close() {
        work?.cancel()
        work = null
        val prior = dialog
        dialog = null
        prior?.dismiss()
    }

    private data class Candidate(val knot: NearbyKnot, val door: NearbyDoor) {
        val label: String get() {
            val name = listOfNotNull(door.roomName, door.doorName, door.deviceName).joinToString(" / ")
            return "${name.filterNot(Char::isISOControl).take(160)} · KNOT ${knot.knot.id.takeLast(8)} · slot ${door.slot}"
        }
    }
}
