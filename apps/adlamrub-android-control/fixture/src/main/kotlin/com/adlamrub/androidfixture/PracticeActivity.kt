package com.adlamrub.androidfixture

import android.app.Activity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.os.Bundle
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView

class PracticeActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val challenge = intent.getStringExtra("fixture_challenge")?.toLongOrNull(16)
        if (challenge == null || challenge !in 0..0xffffffffL) {
            finish()
            return
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN)
        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(20), dp(20), dp(14))
            isFocusableInTouchMode = true
            setBackgroundColor(Color.WHITE)
        }
        layout.addView(TextView(this).apply {
            text = "Adlamrub Practice Form"
            textSize = 23f
        })
        layout.addView(CaptureMark(this, challenge), LinearLayout.LayoutParams(-1, dp(20)))
        val field = EditText(this).apply {
            id = R.id.practice_note
            hint = "Practice note"
            setSingleLine(true)
            setSelectAllOnFocus(false)
        }
        val status = TextView(this).apply {
            id = R.id.practice_status
            text = "No note saved"
        }
        val save = Button(this).apply {
            id = R.id.practice_save
            text = "Save practice note"
            isAllCaps = false
            setOnClickListener {
                status.text = if (field.text.isEmpty()) "No note to save" else "Practice note saved"
            }
        }
        layout.addView(field)
        layout.addView(save)
        layout.addView(status)
        setContentView(layout)
        layout.requestFocus()
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).toInt()
}

private class CaptureMark(context: Context, challenge: Long) : View(context) {
    private val paint = Paint()
    private val colors = IntArray(16) { index ->
        val menu = intArrayOf(Color.RED, Color.GREEN, Color.BLUE, Color.YELLOW)
        menu[((challenge shr (30 - 2 * index)) and 3).toInt()]
    }
    private var pulse = false

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        val unit = minOf(width / 18, (14 * resources.displayMetrics.density).toInt()).toFloat()
        if (unit <= 0) return
        val stripe = intArrayOf(Color.MAGENTA, *colors, Color.CYAN)
        val line = height * 0.72f
        for ((i, color) in stripe.withIndex()) {
            paint.color = color
            canvas.drawRect(i * unit, 0f, (i + 1) * unit, line, paint)
        }
        pulse = !pulse
        paint.color = if (pulse) Color.BLACK else Color.WHITE
        canvas.drawRect(0f, line, unit, height.toFloat(), paint)
        postInvalidateDelayed(300)
    }
}
