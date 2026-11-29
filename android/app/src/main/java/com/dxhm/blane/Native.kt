package com.dxhm.blane

/**
 * Thin Kotlin wrapper around the Rust core (`libblane_mobile.so`).
 *
 * Everything is synchronous on the Rust side; [poll] returns a JSON array of
 * events, which the UI thread drains on a timer.
 */
object Native {
    init {
        System.loadLibrary("blane_mobile")
    }

    external fun start(configJson: String): Long
    external fun poll(handle: Long): String?
    external fun send(handle: Long, text: String): Int
    external fun command(handle: Long, commandJson: String): Int
    external fun sendFile(handle: Long, path: String): Int
    external fun stop(handle: Long)
    external fun version(): String
}
