package com.adlamrub.course

import android.app.Activity
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.security.SecureRandom

class CourseActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private lateinit var status: TextView
    private lateinit var pairing: TextView

    private val refresh = object : Runnable {
        override fun run() {
            val link = PairLink.current
            val message = when {
                link?.paired == true -> "Development host paired."
                link != null -> "Pairing token\n${link.token}"
                else -> "Local pairing is off."
            }
            if (pairing.text.toString() != message) pairing.text = message
            val access = if (CourseControl.access != null) "Accessibility is enabled." else "Enable Practice Controls in Accessibility settings."
            val capture = CourseControl.capture?.status ?: "Capture is off."
            status.text = "$access\n$capture"
            handler.postDelayed(this, 500)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val padding = (20 * resources.displayMetrics.density).toInt()
            setPadding(padding, padding, padding, padding)
        }
        root.addView(TextView(this).apply {
            text = "adlamrub · Course Control"
            textSize = 24f
            isAccessibilityHeading = true
        })
        root.addView(TextView(this).apply {
            text = "Shares only verified practice controls with the paired development host. Review each action in Adlamrub."
        })
        fun button(label: String, action: () -> Unit) {
            root.addView(Button(this).apply {
                text = label
                setOnClickListener { action() }
            })
        }
        button("Enable Practice Controls") { startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }
        button("Enable local pairing") {
            PairLink.current?.close()
            try {
                PairLink.current = PairLink()
            } catch (_: java.io.IOException) {
                pairing.text = "Local pairing is unavailable."
            }
        }
        button("Open practice form", ::openFixture)
        button("Start app capture", ::chooseCapture)
        button("Stop sharing") {
            CourseControl.challenge = null
            CourseControl.capture = null
            stopService(Intent(this, CaptureService::class.java))
            PairLink.current?.close()
        }
        pairing = TextView(this).apply { setTextIsSelectable(true) }
        status = TextView(this)
        root.addView(pairing)
        root.addView(status)
        setContentView(ScrollView(this).apply { addView(root) })
    }

    override fun onResume() {
        super.onResume()
        handler.post(refresh)
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    private fun openFixture() {
        if (packageManager.checkSignatures(packageName, FIXTURE) != PackageManager.SIGNATURE_MATCH) {
            status.text = "Install the practice APK built with the same course signing key."
            return
        }
        CourseControl.capture = null
        stopService(Intent(this, CaptureService::class.java))
        val challenge = SecureRandom().nextInt().toLong() and 0xffffffffL
        CourseControl.challenge = challenge
        val launch = Intent().setComponent(ComponentName(FIXTURE, "$FIXTURE.PracticeActivity"))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
            .putExtra("fixture_challenge", challenge.toString(16))
        startActivity(launch)
    }

    @Suppress("DEPRECATION")
    private fun chooseCapture() {
        if (CourseControl.challenge == null || CourseControl.capture != null) return
        val manager = getSystemService(MediaProjectionManager::class.java)
        startActivityForResult(manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForUserChoice()), 13)
    }

    @Deprecated("Uses the platform result to carry one-use MediaProjection consent.")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != 13 || resultCode != RESULT_OK || data == null || CourseControl.challenge == null) return
        val bounds = windowManager.maximumWindowMetrics.bounds
        startForegroundService(Intent(this, CaptureService::class.java)
            .putExtra("capture_result", resultCode).putExtra("capture_data", data)
            .putExtra("display_width", bounds.width()).putExtra("display_height", bounds.height()))
    }
}
