package com.adlamrub.course

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.InputStream
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

private const val LIMIT = 8192
private const val PAIR_MS = 600_000L

internal class PairLink : Closeable {
    val token = ByteArray(32).also { SecureRandom().nextBytes(it) }.joinToString("") {
        "%02x".format(it.toInt() and 255)
    }
    private val listener = LocalServerSocket("adlamrub.course.${token.take(16)}")
    private val handler = Handler(Looper.getMainLooper())
    private val expires = SystemClock.elapsedRealtime() + PAIR_MS
    @Volatile private var socket: LocalSocket? = null
    @Volatile var paired = false
        private set
    @Volatile var closed = false
        private set

    init {
        handler.postDelayed({ close() }, PAIR_MS)
        thread(name = "adlamrub-adb", isDaemon = true) { listen() }
    }

    private fun listen() {
        try {
            while (!closed && !paired) {
                listener.accept().use { connection ->
                    socket = connection
                    try {
                        if (connection.peerCredentials.uid !in setOf(0, 2000)) return@use
                        connection.soTimeout = 2_000
                        val input = BufferedInputStream(connection.inputStream)
                        val pair = readLine(input) ?: return@use
                        val request = JSONObject(pair)
                        if (request.optString("op") != "pair" || !MessageDigest.isEqual(
                                token.toByteArray(), request.optString("token").toByteArray()
                            ) || !live(connection)) return@use
                        paired = true
                        listener.close()
                        connection.soTimeout = 0
                        respond(connection, JSONObject().put("value", JSONObject.NULL))
                        serve(connection, input)
                    } catch (_: Exception) {
                        // Connection failures do not retry an input.
                    } finally {
                        socket = null
                    }
                }
            }
        } catch (_: java.io.IOException) {
            // Stop or expiry closes the listener to release accept().
        } finally {
            handler.post { close() }
        }
    }

    private fun serve(connection: LocalSocket, input: InputStream) {
        while (live(connection)) {
            val line = readLine(input) ?: return
            val task = FutureTask {
                try {
                    JSONObject().put("value", CourseControl.handle(JSONObject(line)) { live(connection) })
                } catch (error: Rejected) {
                    errorResponse(error.code, error.message ?: "The practice action was rejected.")
                } catch (_: RuntimeException) {
                    errorResponse("invalid_control_request", "The course device could not read the control request.")
                }
            }
            handler.post(task)
            try {
                respond(connection, task.get(2, TimeUnit.SECONDS))
            } finally {
                task.cancel(false)
            }
        }
    }

    private fun live(connection: LocalSocket): Boolean {
        if (closed || SystemClock.elapsedRealtime() >= expires || socket !== connection) return false
        return try {
            val poll = StructPollfd().apply {
                fd = connection.fileDescriptor
                events = OsConstants.POLLHUP.toShort()
            }
            Os.poll(arrayOf(poll), 0) == 0
        } catch (_: Exception) {
            false
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        runCatching { listener.close() }
        runCatching { socket?.close() }
        if (current === this) {
            current = null
            CourseControl.revokeRun()
        }
    }

    companion object {
        var current: PairLink? = null
    }
}

private fun readLine(input: InputStream): String? {
    val bytes = ByteArrayOutputStream()
    while (bytes.size() < LIMIT - 1) {
        when (val byte = input.read()) {
            -1 -> return null
            10 -> return bytes.toString(Charsets.UTF_8.name())
            else -> bytes.write(byte)
        }
    }
    return null
}

private fun respond(connection: LocalSocket, response: JSONObject) {
    val data = ("$response\n").toByteArray(Charsets.UTF_8)
    if (data.size > LIMIT) throw IllegalArgumentException("Control response exceeds its limit")
    connection.outputStream.write(data)
    connection.outputStream.flush()
}

private fun errorResponse(code: String, message: String) =
    JSONObject().put("error", JSONObject().put("code", code).put("message", message))
