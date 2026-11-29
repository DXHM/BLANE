package com.dxhm.blane

import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.method.ScrollingMovementMethod
import android.view.Gravity
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray
import org.json.JSONObject

/**
 * Minimal BLANE client: server field, nickname field, transcript view and an
 * input line. The UI is built in code so the sample stays dependency-free.
 */
class MainActivity : AppCompatActivity() {

    private var handle: Long = 0
    private lateinit var transcript: TextView
    private lateinit var input: EditText
    private lateinit var status: TextView
    private val ui = Handler(Looper.getMainLooper())

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(32, 32, 32, 32)
        }

        status = TextView(this).apply {
            text = Native.version()
            textSize = 12f
        }
        root.addView(status)

        val server = EditText(this).apply {
            setText("192.168.1.10:14514")
            hint = "relay host:port"
        }
        root.addView(server)

        val connect = Button(this).apply {
            text = "Connect"
            setOnClickListener { connectTo(server.text.toString()) }
        }
        root.addView(connect)

        transcript = TextView(this).apply {
            textSize = 14f
            setTextIsSelectable(true)
            movementMethod = ScrollingMovementMethod()
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f
            )
        }
        root.addView(ScrollView(this).apply { addView(transcript) })

        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        input = EditText(this).apply {
            hint = "message, or /command"
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        row.addView(input)
        row.addView(Button(this).apply {
            text = "Send"
            setOnClickListener { sendCurrent() }
        })
        root.addView(row)

        setContentView(root)
        ui.postDelayed(poller, 250)
    }

    private fun connectTo(hostPort: String) {
        val parts = hostPort.split(":")
        val host = parts.getOrNull(0)?.ifBlank { "127.0.0.1" } ?: "127.0.0.1"
        val port = parts.getOrNull(1)?.toIntOrNull() ?: 14514
        val config = JSONObject()
            .put("server", "$host:$port")
            .put("name", "android-" + (1000..9999).random())
            .put("room", "lobby")
            .toString()

        if (handle != 0L) Native.stop(handle)
        handle = Native.start(config)
        append("connecting to $host:$port ...")
    }

    private fun sendCurrent() {
        val text = input.text.toString().trim()
        if (text.isEmpty() || handle == 0L) return
        input.setText("")
        val rc = if (text.startsWith("/file ")) {
            Native.sendFile(handle, text.removePrefix("/file ").trim())
        } else if (text.startsWith("/")) {
            Native.command(handle, JSONObject().put("cmd", text.removePrefix("/").substringBefore(' ')).toString())
        } else {
            Native.send(handle, text)
        }
        if (rc != 0) append("send failed ($rc)")
    }

    private val poller = object : Runnable {
        override fun run() {
            if (handle != 0L) {
                Native.poll(handle)?.let { drain(it) }
            }
            ui.postDelayed(this, 250)
        }
    }

    private fun drain(json: String) {
        val array = JSONArray(json)
        for (i in 0 until array.length()) {
            val ev = array.getJSONObject(i)
            when (ev.optString("type")) {
                "message" -> append("<${ev.optString("from")}> ${ev.optString("text")}")
                "presence" -> append("* ${ev.optString("name")} ${ev.optString("event")}")
                "joined" -> append("joined #${ev.optString("room")}")
                "notice" -> append("! ${ev.optString("text")}")
                "file_done" -> append("file ${ev.optString("name")} verified=${ev.optBoolean("verified")}")
                "error", "disconnected" -> append("!! ${ev.optString("message", ev.optString("type"))}")
                else -> Unit
            }
        }
    }

    private fun append(line: String) {
        ui.post { transcript.append(line + "\n") }
    }

    override fun onDestroy() {
        ui.removeCallbacksAndMessages(null)
        if (handle != 0L) {
            Native.stop(handle)
            handle = 0
        }
        super.onDestroy()
    }
}
