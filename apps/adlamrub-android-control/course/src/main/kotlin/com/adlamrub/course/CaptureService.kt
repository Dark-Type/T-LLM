package com.adlamrub.course

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock

class CaptureService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val frames = HandlerThread("practice-frames")
    private lateinit var frameHandler: Handler
    private var projection: MediaProjection? = null
    private var display: VirtualDisplay? = null
    private var reader: ImageReader? = null
    private var lease: SharedCapture? = null
    private var deviceWidth = 0
    private var deviceHeight = 0
    private var contentSize: Pair<Int, Int>? = null
    @Volatile private var visible = true
    @Volatile private var epoch = 0

    private val projectionEvents = object : MediaProjection.Callback() {
        override fun onStop() {
            finishCapture()
        }

        override fun onCapturedContentResize(width: Int, height: Int) {
            val active = lease ?: return
            val virtual = display ?: return
            val size = width to height
            if (contentSize == size) return
            contentSize = size
            ++epoch
            active.proof = null
            CourseControl.revokeRun()
            val contentShort = minOf(width, height)
            val contentLong = maxOf(width, height)
            val displayShort = minOf(deviceWidth, deviceHeight)
            val displayLong = maxOf(deviceWidth, deviceHeight)
            val eligible = contentShort > 0 && contentShort <= displayShort && contentLong <= displayLong &&
                (contentShort <= displayShort - 12 || contentLong <= displayLong - 12)
            if (!eligible) {
                active.status = "Choose a single practice app window. Use split screen if it fills the display."
                virtual.surface = null
                reader?.close()
                reader = null
                return
            }
            try {
                val next = surface(width, height, active, size)
                val previous = reader
                reader = next
                try {
                    virtual.resize(next.width, next.height, resources.displayMetrics.densityDpi)
                    virtual.surface = next.surface
                } finally {
                    previous?.close()
                }
            } catch (_: RuntimeException) {
                finishCapture()
            }
        }

        override fun onCapturedContentVisibilityChanged(isVisible: Boolean) {
            visible = isVisible
            if (!isVisible) {
                lease?.proof = null
                CourseControl.revokeRun()
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        frames.start()
        frameHandler = Handler(frames.looper)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null || intent.action == ACTION_STOP) {
            finishCapture()
            return START_NOT_STICKY
        }
        if (projection != null) {
            finishCapture()
            return START_NOT_STICKY
        }
        val result = intent.getParcelableExtra("capture_data", Intent::class.java)
        val challenge = CourseControl.challenge
        deviceWidth = intent.getIntExtra("display_width", 0)
        deviceHeight = intent.getIntExtra("display_height", 0)
        if (result == null || challenge == null || deviceWidth <= 0 || deviceHeight <= 0) {
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            startForeground(1, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            val manager = getSystemService(MediaProjectionManager::class.java)
            val capture = manager.getMediaProjection(intent.getIntExtra("capture_result", 0), result)
            val active = SharedCapture(challenge)
            lease = active
            projection = capture
            CourseControl.capture = active
            visible = true
            capture.registerCallback(projectionEvents, main)
            val initial = surface(deviceWidth, deviceHeight, active, null)
            reader = initial
            display = capture.createVirtualDisplay(
                "Adlamrub practice", initial.width, initial.height, resources.displayMetrics.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, initial.surface, null, main
            ) ?: throw IllegalStateException("Projection surface unavailable")
            main.postDelayed({ if (lease === active) finishCapture() }, CONTROL_MS)
        } catch (_: RuntimeException) {
            finishCapture()
        }
        return START_NOT_STICKY
    }

    private fun surface(width: Int, height: Int, active: SharedCapture, original: Pair<Int, Int>?): ImageReader {
        val scale = minOf(1.0, 960.0 / maxOf(width, height))
        val stage = epoch
        return ImageReader.newInstance(
            maxOf(1, (width * scale).toInt()), maxOf(1, (height * scale).toInt()), PixelFormat.RGBA_8888, 2
        ).apply {
            setOnImageAvailableListener({ source ->
                try {
                    source.acquireLatestImage()?.use { image ->
                        if (original != null && visible && stage == epoch) {
                            val plane = image.planes.first()
                            val match = CaptureMark.matches(
                                plane.buffer, image.width, image.height, plane.rowStride, plane.pixelStride, active.challenge
                            )
                            if (stage == epoch && visible) {
                                active.proof = if (match) FrameProof(original.first, original.second, SystemClock.elapsedRealtime()) else null
                                active.status = if (match) "Practice frame verified. Keep the form in the foreground."
                                else "Waiting for the selected practice form."
                            }
                        }
                    }
                } catch (_: IllegalStateException) {
                    if (stage == epoch) active.proof = null
                }
            }, frameHandler)
        }
    }

    private fun notification(): Notification {
        val channel = NotificationChannel("practice_capture", "Practice capture", NotificationManager.IMPORTANCE_LOW)
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        val stop = PendingIntent.getService(
            this, 0, Intent(this, CaptureService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE
        )
        return Notification.Builder(this, channel.id)
            .setSmallIcon(android.R.drawable.ic_menu_camera)
            .setContentTitle("Adlamrub practice window")
            .setContentText("Stop sharing to revoke input on the practice form.")
            .addAction(Notification.Action.Builder(null, "Stop sharing", stop).build())
            .setOngoing(true).build()
    }

    private fun finishCapture() {
        releaseCapture()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun releaseCapture() {
        ++epoch
        val active = lease
        if (active != null && CourseControl.capture === active) CourseControl.capture = null
        lease = null
        contentSize = null
        display?.release()
        display = null
        reader?.close()
        reader = null
        projection?.apply {
            unregisterCallback(projectionEvents)
            stop()
        }
        projection = null
    }

    override fun onDestroy() {
        releaseCapture()
        frames.quitSafely()
        super.onDestroy()
    }

    companion object {
        const val ACTION_STOP = "com.adlamrub.course.STOP_CAPTURE"
    }
}
