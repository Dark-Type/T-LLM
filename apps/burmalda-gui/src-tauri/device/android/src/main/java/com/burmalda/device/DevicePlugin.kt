package com.burmalda.device

import android.Manifest
import android.app.Activity
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.util.Base64
import androidx.appcompat.app.AppCompatActivity
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin
import java.nio.ByteBuffer
import java.nio.ByteOrder

@TauriPlugin(permissions = [
    Permission(strings = [Manifest.permission.RECORD_AUDIO], alias = "microphone"),
    Permission(strings = [Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT], alias = "bluetooth"),
])
class DevicePlugin(private val activity: Activity) : Plugin(activity) {
    private var recording: Mic? = null
    private val cube = CubePanel(activity)

    @Command
    fun voiceStart(invoke: Invoke) {
        if (getPermissionState("microphone") == PermissionState.GRANTED) microphonePermission(invoke)
        else requestPermissionForAlias("microphone", invoke, "microphonePermission")
    }

    @PermissionCallback
    @Synchronized
    fun microphonePermission(invoke: Invoke) {
        if (getPermissionState("microphone") != PermissionState.GRANTED) {
            invoke.reject("Microphone permission was denied.")
            return
        }
        if (recording != null) { invoke.reject("A recording is already active."); return }
        try {
            recording = Mic.start()
            invoke.resolve()
        } catch (_: Exception) {
            invoke.reject("Could not start the microphone.")
        }
    }

    @Command
    @Synchronized
    fun voicePreview(invoke: Invoke) {
        val mic = recording
        if (mic == null) { invoke.reject("The recording was cancelled."); return }
        try { invoke.resolveObject(Base64.encodeToString(mic.snapshot(), Base64.NO_WRAP)) }
        catch (_: Exception) { invoke.reject("Speak for a moment to start transcription.") }
    }

    @Command
    fun voiceFinish(invoke: Invoke) {
        val mic = takeRecording()
        if (mic == null) { invoke.reject("The recording was cancelled."); return }
        Thread {
            try { invoke.resolveObject(Base64.encodeToString(mic.wav(), Base64.NO_WRAP)) }
            catch (_: Exception) { invoke.reject("The recording expired or was too short.") }
        }.start()
    }

    @Command
    fun voiceCancel(invoke: Invoke) {
        takeRecording()?.stop()
        invoke.resolve()
    }

    @Command
    fun cubeAvailable(invoke: Invoke) = invoke.resolveObject(cube.available)

    @Command
    fun cubeOpen(invoke: Invoke) {
        if (!cube.available) { invoke.reject("CubeTouch is unavailable in this build."); return }
        if (getPermissionState("bluetooth") == PermissionState.GRANTED) bluetoothPermission(invoke)
        else requestPermissionForAlias("bluetooth", invoke, "bluetoothPermission")
    }

    @PermissionCallback
    fun bluetoothPermission(invoke: Invoke) {
        if (getPermissionState("bluetooth") != PermissionState.GRANTED) invoke.reject("Bluetooth permission was denied.")
        else activity.runOnUiThread { cube.open(); invoke.resolve() }
    }

    override fun onStop(activity: AppCompatActivity) { takeRecording()?.stop(); cube.close() }

    @Synchronized
    private fun takeRecording(): Mic? = recording.also { recording = null }
}

private class Mic(private val recorder: AudioRecord) {
    private val samples = ShortArray(480_000)
    @Volatile private var active = true
    @Volatile private var count = 0
    private var expired = false
    private val reader = Thread {
        val deadline = android.os.SystemClock.elapsedRealtime() + 30_000
        try {
            while (active && count < samples.size && android.os.SystemClock.elapsedRealtime() < deadline) {
                val length = recorder.read(samples, count, minOf(1600, samples.size - count), AudioRecord.READ_BLOCKING)
                if (length <= 0) break
                count += length
            }
            expired = active
        } finally {
            synchronized(recorder) {
                runCatching { recorder.stop() }
                recorder.release()
            }
        }
    }

    fun stop() { active = false }

    fun wav(): ByteArray {
        stop()
        reader.join(3000)
        check(!reader.isAlive && !expired)
        return snapshot()
    }

    fun snapshot(): ByteArray {
        val length = count
        check(length >= 1600)
        val audio = ByteBuffer.allocate(44 + length * 2).order(ByteOrder.LITTLE_ENDIAN)
        audio.put("RIFF".toByteArray()).putInt(36 + length * 2).put("WAVEfmt ".toByteArray())
        audio.putInt(16).putShort(1).putShort(1).putInt(16000).putInt(32000).putShort(2).putShort(16)
        audio.put("data".toByteArray()).putInt(length * 2)
        repeat(length) { audio.putShort(samples[it]) }
        return audio.array()
    }

    companion object {
        @Suppress("MissingPermission")
        fun start(): Mic {
            val buffer = AudioRecord.getMinBufferSize(16000, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
            check(buffer > 0)
            val recorder = AudioRecord(MediaRecorder.AudioSource.MIC, 16000, AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT, maxOf(buffer, 6400))
            try {
                check(recorder.state == AudioRecord.STATE_INITIALIZED)
                recorder.startRecording()
                check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
                return Mic(recorder).also { it.reader.start() }
            } catch (error: Exception) { recorder.release(); throw error }
        }
    }
}
