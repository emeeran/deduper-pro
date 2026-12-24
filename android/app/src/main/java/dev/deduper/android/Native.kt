package dev.deduper.android

import org.json.JSONArray
import org.json.JSONObject

/** The Rust core (crates/deduper-android). Every call blocks: use it off the main thread. */
object Native {
    init {
        System.loadLibrary("deduper_android")
    }

    external fun init(filesDir: String, cacheDir: String)
    external fun scan(request: String): String
    external fun progress(): String
    external fun cancel()
    external fun groups(from: Int, count: Int): String
    external fun setMarked(file: Int, marked: Boolean): String
    external fun setKeeper(group: Int, file: Int): String
    external fun apply(action: String, dest: String): String
    external fun history(): String
    external fun undo(batch: Long): String

    /** A reply as JSON; a reply with "error" becomes an exception. */
    fun obj(reply: String): JSONObject {
        val o = JSONObject(reply)
        if (o.has("error")) throw IllegalStateException(o.getString("error"))
        return o
    }

    fun arr(reply: String): JSONArray {
        if (reply.startsWith("{")) obj(reply)
        return JSONArray(reply)
    }
}
