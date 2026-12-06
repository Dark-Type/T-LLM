package com.adlamrub.course

import java.nio.ByteBuffer
import kotlin.math.abs

internal object CaptureMark {
    private val colors = intArrayOf(0xff0000, 0x00ff00, 0x0000ff, 0xffff00)

    fun matches(
        buffer: ByteBuffer, width: Int, height: Int, rowStride: Int, pixelStride: Int, challenge: Long
    ): Boolean {
        if (width !in 73..1024 || height !in 12..1024 || pixelStride != 4 ||
            rowStride < 4 * width || buffer.limit() < rowStride * (height - 1) + 4 * width) return false
        val stripe = IntArray(18) { index ->
            when (index) {
                0 -> 0xff00ff
                17 -> 0x00ffff
                else -> colors[((challenge shr (32 - 2 * index)) and 3).toInt()]
            }
        }
        fun near(x: Int, y: Int, color: Int): Boolean {
            val index = y * rowStride + x * pixelStride
            return abs((buffer.get(index).toInt() and 255) - (color shr 16)) <= 35 &&
                abs((buffer.get(index + 1).toInt() and 255) - ((color shr 8) and 255)) <= 35 &&
                abs((buffer.get(index + 2).toInt() and 255) - (color and 255)) <= 35
        }
        for (y in 1 until height step 4) {
            for (x in 0 until width - 72 step 2) {
                if (!near(x, y, stripe[0]) || (x > 1 && near(x - 2, y, stripe[0]))) continue
                val start = if (x > 0 && near(x - 1, y, stripe[0])) x - 1 else x
                var end = x + 1
                while (end < width && end - start <= 60 && near(end, y, stripe[0])) end++
                val unit = end - start
                if (unit !in 4..60) continue
                val predicted = start + 17 * unit
                for (finish in maxOf(end, predicted - 20) until minOf(width, predicted + 21)) {
                    if (!near(finish, y, stripe[17])) continue
                    val step = (finish - start) / 17.0
                    if (step >= 4 && (0..16).all { near(start + ((it + .5) * step).toInt(), y, stripe[it]) }) {
                        return true
                    }
                }
            }
        }
        return false
    }
}
