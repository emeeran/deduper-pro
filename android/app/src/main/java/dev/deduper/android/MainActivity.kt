package dev.deduper.android

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Typeface
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.format.DateFormat
import android.text.format.Formatter
import android.util.LruCache
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.CheckBox
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.recyclerview.widget.LinearLayoutManager
import androidx.recyclerview.widget.RecyclerView
import com.google.android.material.button.MaterialButton
import com.google.android.material.card.MaterialCardView
import com.google.android.material.materialswitch.MaterialSwitch
import com.google.android.material.progressindicator.LinearProgressIndicator
import com.google.android.material.snackbar.Snackbar
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors

/**
 * One activity, four screens built in code: choose folders, scanning, results, history.
 * The core does the work in Rust (see Native); this class only shows it.
 */
class MainActivity : AppCompatActivity() {
    private val worker = Executors.newSingleThreadExecutor()
    private val thumbs = Executors.newFixedThreadPool(2)
    private val main = Handler(Looper.getMainLooper())
    private val storage: File = Environment.getExternalStorageDirectory()
    private var screen = "home"
    private var scanning = false

    // Choices on the first screen, kept while the app runs.
    private val folderChoices = linkedMapOf(
        "Whole phone storage" to "",
        "Camera (DCIM)" to Environment.DIRECTORY_DCIM,
        "Pictures" to Environment.DIRECTORY_PICTURES,
        "Downloads" to Environment.DIRECTORY_DOWNLOADS,
        "Documents" to Environment.DIRECTORY_DOCUMENTS,
        "Music" to Environment.DIRECTORY_MUSIC,
        "Movies" to Environment.DIRECTORY_MOVIES,
        "WhatsApp" to "Android/media/com.whatsapp/WhatsApp/Media",
    )
    private val chosen = mutableSetOf("Whole phone storage")
    private var photos = true
    private var music = false
    private var documents = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Native.init(filesDir.path, cacheDir.path)
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when {
                    scanning -> Native.cancel()
                    screen != "home" -> showHome()
                    else -> finish()
                }
            }
        })
        showHome()
    }

    override fun onResume() {
        super.onResume()
        // Back from the permission settings page.
        if (screen == "home") showHome()
    }

    // -----------------------------------------------------------------------------------------
    // Small view helpers

    private fun dp(v: Int) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).toInt()

    private fun text(s: String, size: Float = 15f, bold: Boolean = false, dim: Boolean = false) = TextView(this).apply {
        text = s
        textSize = size
        if (bold) setTypeface(typeface, Typeface.BOLD)
        if (dim) alpha = 0.7f
    }

    private fun button(label: String, outlined: Boolean = false, onClick: () -> Unit) =
        MaterialButton(this, null, if (outlined) com.google.android.material.R.attr.materialButtonOutlinedStyle else com.google.android.material.R.attr.materialButtonStyle).apply {
            text = label
            setOnClickListener { onClick() }
        }

    private fun column(pad: Int = 16) = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(pad), dp(pad), dp(pad), dp(pad))
    }

    private fun card(vararg views: View) = MaterialCardView(this).apply {
        val inner = column(16)
        views.forEach { inner.addView(it) }
        addView(inner)
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(12) }
    }

    private fun size(bytes: Long): String = Formatter.formatShortFileSize(this, bytes)

    private fun fail(e: Throwable) = AlertDialog.Builder(this).setTitle("Something went wrong").setMessage(e.message ?: e.toString()).setPositiveButton("OK", null).show()

    /** Run [work] on the worker thread, then [done] on the main thread with its result. */
    private fun <T> background(work: () -> T, done: (T) -> Unit) {
        worker.execute {
            val r = runCatching(work)
            main.post { r.fold(done, ::fail) }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Permission

    private fun hasAccess(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Environment.isExternalStorageManager()
        else checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED

    private fun askAccess() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName")))
            } catch (e: Exception) {
                startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
            }
        } else {
            requestPermissions(arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE), 1)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        showHome()
    }

    // -----------------------------------------------------------------------------------------
    // Home: folders and what to look for

    private fun showHome() {
        screen = "home"
        val col = column(20)
        col.addView(text("Deduper", 28f, bold = true))
        col.addView(text("Find duplicate files and free up space. Nothing changes until you choose what to do.", dim = true))

        if (!hasAccess()) {
            col.addView(card(
                text("Allow access to your files", 17f, bold = true),
                text("Deduper reads your files on this phone to compare them. It has no internet access and sends nothing anywhere."),
                button("Allow access") { askAccess() },
            ))
        }

        val boxes = mutableListOf<CheckBox>()
        val folderCard = column(0)
        folderChoices.keys.forEach { label ->
            val path = folderChoices.getValue(label)
            if (path.isNotEmpty() && !File(storage, path).isDirectory) return@forEach
            val cb = CheckBox(this).apply {
                text = label
                isChecked = label in chosen
                setOnCheckedChangeListener { _, on ->
                    if (on) chosen.add(label) else chosen.remove(label)
                    if (label == "Whole phone storage") boxes.drop(1).forEach { it.isEnabled = !on }
                }
            }
            boxes.add(cb)
            folderCard.addView(cb)
        }
        boxes.drop(1).forEach { it.isEnabled = "Whole phone storage" !in chosen }
        col.addView(card(text("Where to look", 17f, bold = true), folderCard))

        fun switch(label: String, sub: String, on: Boolean, set: (Boolean) -> Unit) = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(MaterialSwitch(this@MainActivity).apply {
                text = label
                isChecked = on
                setOnCheckedChangeListener { _, v -> set(v) }
            })
            addView(text(sub, 13f, dim = true))
        }
        col.addView(card(
            text("Also find look-alikes", 17f, bold = true),
            text("Exact copies are always found.", 13f, dim = true),
            switch("Similar photos", "Resized, re-saved, cropped or edited copies", photos) { photos = it },
            switch("The same songs", "Matched by title, artist and length", music) { music = it },
            switch("Similar documents", "Text files and e-books with the same text", documents) { documents = it },
        ))

        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.END
            setPadding(0, dp(16), 0, 0)
            addView(button("History", outlined = true) { showHistory() })
            addView(View(this@MainActivity), LinearLayout.LayoutParams(dp(12), 1))
            addView(button("Scan") { startScan() }.apply { isEnabled = hasAccess() })
        }
        col.addView(row)
        setContentView(ScrollView(this).apply { addView(col) })
    }

    // -----------------------------------------------------------------------------------------
    // Scanning

    private fun startScan() {
        val roots = if ("Whole phone storage" in chosen) listOf(storage.path)
        else folderChoices.filterKeys { it in chosen }.values.map { File(storage, it).path }
        if (roots.isEmpty()) {
            Snackbar.make(window.decorView, "Choose at least one folder", Snackbar.LENGTH_SHORT).show()
            return
        }
        val request = JSONObject().apply {
            put("roots", org.json.JSONArray(roots))
            put("photos", photos)
            put("music", music)
            put("documents", documents)
        }
        screen = "scan"
        scanning = true
        val col = column(24)
        val stage = text("Starting…", 20f, bold = true)
        val counts = text("", dim = true)
        val bar = LinearProgressIndicator(this).apply { isIndeterminate = true }
        col.addView(stage)
        col.addView(counts)
        col.addView(bar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(16); bottomMargin = dp(16) })
        col.addView(text("The scan runs gently in the background so your phone stays responsive.", 13f, dim = true))
        col.addView(button("Stop", outlined = true) { Native.cancel() })
        setContentView(col)

        val stageNames = mapOf(
            "Walking" to "Listing files", "SizeBucketing" to "Comparing sizes", "PartialHash" to "Comparing contents",
            "FullHash" to "Confirming copies", "Photos" to "Looking at photos", "Music" to "Listening to music",
            "Documents" to "Reading documents", "Grouping" to "Grouping", "Done" to "Done",
        )
        val poll = object : Runnable {
            override fun run() {
                if (!scanning) return
                val p = JSONObject(Native.progress())
                stage.text = stageNames[p.getString("stage")] ?: "Starting…"
                counts.text = "${p.getLong("files")} files looked at"
                val total = p.getLong("total")
                if (total > 0) {
                    bar.isIndeterminate = false
                    bar.setProgressCompat((p.getLong("done") * 100 / total).toInt(), true)
                } else bar.isIndeterminate = true
                main.postDelayed(this, 300)
            }
        }
        main.post(poll)
        background({ Native.obj(Native.scan(request.toString())) }) { summary ->
            scanning = false
            showResults(summary)
        }
    }

    // -----------------------------------------------------------------------------------------
    // Results

    private sealed class Row {
        class Header(val title: String) : Row()
        class FileRow(val group: Int, val index: Int, val path: String, val size: Long, val mtime: Long, var keeper: Boolean, var marked: Boolean, val photo: Boolean) : Row()
    }

    private val thumbCache = object : LruCache<String, Bitmap>(8 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap) = value.byteCount
    }
    private val gone = mutableSetOf<String>()

    private fun showResults(summary: JSONObject) {
        screen = "results"
        gone.clear()
        val groupCount = summary.getInt("groups")
        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val head = column(16)
        head.addView(text(if (groupCount == 0) "No duplicates found" else "$groupCount groups of duplicates", 22f, bold = true))
        head.addView(text("${size(summary.getLong("reclaimable"))} can be freed · ${summary.getLong("files")} files looked at" + if (summary.getBoolean("cancelled")) " · stopped early" else "", dim = true))
        root.addView(head)

        val rows = mutableListOf<Row>()
        var loaded = 0
        val list = RecyclerView(this)
        val selected = text("", bold = true)
        val moveBtn = button("Move to dupes-found") {}
        val deleteBtn = button("Delete", outlined = true) {}

        fun updateSelection(s: JSONObject) {
            val n = s.getInt("selected")
            selected.text = "$n selected · ${size(s.getLong("selected_bytes"))}"
            moveBtn.isEnabled = n > 0
            deleteBtn.isEnabled = n > 0
        }

        val adapter = object : RecyclerView.Adapter<RecyclerView.ViewHolder>() {
            override fun getItemCount() = rows.size
            override fun getItemViewType(position: Int) = if (rows[position] is Row.Header) 0 else 1

            override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): RecyclerView.ViewHolder {
                val v: View = if (viewType == 0) text("", 13f, bold = true, dim = true).apply { setPadding(dp(16), dp(16), dp(16), dp(4)) }
                else LinearLayout(this@MainActivity).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    setPadding(dp(8), dp(4), dp(16), dp(4))
                    addView(CheckBox(this@MainActivity))
                    addView(ImageView(this@MainActivity).apply { scaleType = ImageView.ScaleType.CENTER_CROP }, LinearLayout.LayoutParams(dp(48), dp(48)).apply { marginEnd = dp(12) })
                    addView(LinearLayout(this@MainActivity).apply {
                        orientation = LinearLayout.VERTICAL
                        addView(text("", 14f))
                        addView(text("", 12f, dim = true))
                    }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
                }
                v.layoutParams = RecyclerView.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                return object : RecyclerView.ViewHolder(v) {}
            }

            override fun onBindViewHolder(holder: RecyclerView.ViewHolder, position: Int) {
                when (val r = rows[position]) {
                    is Row.Header -> (holder.itemView as TextView).text = r.title
                    is Row.FileRow -> bindFile(holder.itemView as LinearLayout, r)
                }
            }

            fun bindFile(v: LinearLayout, r: Row.FileRow) {
                val cb = v.getChildAt(0) as CheckBox
                val img = v.getChildAt(1) as ImageView
                val texts = v.getChildAt(2) as LinearLayout
                val f = File(r.path)
                (texts.getChildAt(0) as TextView).text = f.name
                val where = f.parent?.removePrefix(storage.path)?.ifEmpty { "/" } ?: ""
                val date = DateFormat.getDateFormat(this@MainActivity).format(r.mtime * 1000)
                (texts.getChildAt(1) as TextView).text = (if (r.keeper) "Kept · " else "") + "${size(r.size)} · $date · $where"
                v.alpha = if (r.path in gone) 0.35f else 1f
                cb.setOnCheckedChangeListener(null)
                cb.isChecked = r.marked
                cb.isEnabled = !r.keeper && r.path !in gone
                cb.setOnCheckedChangeListener { _, on ->
                    r.marked = on
                    runCatching { updateSelection(Native.obj(Native.setMarked(r.index, on))) }.onFailure(::fail)
                }
                v.setOnLongClickListener {
                    if (r.path in gone) return@setOnLongClickListener true
                    AlertDialog.Builder(this@MainActivity).setTitle(f.name).setItems(arrayOf("Keep this one", "Open")) { _, which ->
                        when (which) {
                            0 -> runCatching {
                                updateSelection(Native.obj(Native.setKeeper(r.group, r.index)))
                                reloadGroup(r.group)
                            }.onFailure(::fail)
                            1 -> openFile(f)
                        }
                    }.show()
                    true
                }
                img.setImageBitmap(null)
                img.visibility = if (r.photo) View.VISIBLE else View.GONE
                if (r.photo) loadThumb(img, r.path)
            }

            fun reloadGroup(group: Int) {
                val g = Native.arr(Native.groups(group, 1)).getJSONObject(0)
                val files = g.getJSONArray("files")
                for (i in 0 until files.length()) {
                    val o = files.getJSONObject(i)
                    rows.filterIsInstance<Row.FileRow>().find { it.index == o.getInt("index") }?.apply {
                        keeper = o.getBoolean("keeper")
                        marked = o.getBoolean("marked")
                    }
                }
                notifyDataSetChanged()
            }
        }

        fun loadMore() {
            if (loaded >= groupCount) return
            val batch = Native.arr(Native.groups(loaded, 100))
            val start = rows.size
            for (k in 0 until batch.length()) {
                val g = batch.getJSONObject(k)
                val gi = g.getInt("group")
                val kind = if (g.getBoolean("exact")) "Identical" else "${g.getInt("score")}% alike"
                val cat = g.getString("category").lowercase().replaceFirstChar { it.uppercase() }
                rows.add(Row.Header("$cat · $kind"))
                val files = g.getJSONArray("files")
                for (i in 0 until files.length()) {
                    val o = files.getJSONObject(i)
                    rows.add(Row.FileRow(gi, o.getInt("index"), o.getString("path"), o.getLong("size"), o.getLong("mtime"), o.getBoolean("keeper"), o.getBoolean("marked"), cat == "Photo"))
                }
            }
            loaded += batch.length()
            adapter.notifyItemRangeInserted(start, rows.size - start)
        }

        list.layoutManager = LinearLayoutManager(this)
        list.adapter = adapter
        list.addOnScrollListener(object : RecyclerView.OnScrollListener() {
            override fun onScrolled(rv: RecyclerView, dx: Int, dy: Int) {
                val last = (rv.layoutManager as LinearLayoutManager).findLastVisibleItemPosition()
                if (last > rows.size - 30) runCatching { loadMore() }.onFailure(::fail)
            }
        })
        runCatching { loadMore() }.onFailure(::fail)
        root.addView(list, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(8), dp(16), dp(16))
            addView(selected)
            addView(LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.END
                addView(button("New scan", outlined = true) { showHome() })
                addView(View(this@MainActivity), LinearLayout.LayoutParams(0, 1, 1f))
                addView(deleteBtn)
                addView(View(this@MainActivity), LinearLayout.LayoutParams(dp(8), 1))
                addView(moveBtn)
            })
        }
        if (groupCount > 0) root.addView(bar)
        updateSelection(summary)

        fun act(action: String) {
            background({ Native.obj(Native.apply(action, File(storage, "dupes-found").path)) }) { rep ->
                val changed = rep.getJSONArray("changed")
                val paths = mutableListOf<String>()
                for (i in 0 until changed.length()) {
                    val c = changed.getJSONObject(i)
                    gone.add(c.getString("src"))
                    paths.add(c.getString("src"))
                    if (!c.isNull("dst")) paths.add(c.getString("dst"))
                }
                rows.filterIsInstance<Row.FileRow>().forEach { if (it.path in gone) it.marked = false }
                adapter.notifyDataSetChanged()
                // Keep the gallery and other apps up to date.
                MediaScannerConnection.scanFile(this, paths.toTypedArray(), null, null)
                updateSelection(JSONObject().put("selected", 0).put("selected_bytes", 0))
                val verb = if (action == "move") "Moved" else "Deleted"
                val msg = "$verb ${rep.getInt("done")} files · ${size(rep.getLong("bytes"))} freed"
                val skipped = rep.getJSONArray("skipped").length()
                val snack = Snackbar.make(list, if (skipped > 0) "$msg · $skipped skipped" else msg, Snackbar.LENGTH_LONG)
                if (action == "move" && rep.has("batch")) snack.setAction("Undo") { undo(rep.getLong("batch")) { adapter.notifyDataSetChanged() } }
                snack.show()
                // What the core wants people to know, such as space that is not really freed.
                val warnings = rep.getJSONArray("warnings")
                if (warnings.length() > 0) {
                    AlertDialog.Builder(this).setTitle("Please note")
                        .setMessage((0 until warnings.length()).joinToString("\n\n") { warnings.getString(it) })
                        .setPositiveButton("OK", null).show()
                }
            }
        }
        moveBtn.setOnClickListener {
            AlertDialog.Builder(this).setTitle("Move ${selected.text}?")
                .setMessage("The selected copies go to the dupes-found folder on your phone. You can undo this, or delete that folder later to free the space.")
                .setPositiveButton("Move") { _, _ -> act("move") }.setNegativeButton("Cancel", null).show()
        }
        deleteBtn.setOnClickListener {
            AlertDialog.Builder(this).setTitle("Delete ${selected.text}?")
                .setMessage("The selected copies are deleted for good. Each is checked byte for byte against the copy that is kept first. This cannot be undone.")
                .setPositiveButton("Delete") { _, _ -> act("delete") }.setNegativeButton("Cancel", null).show()
        }
        setContentView(root)
    }

    private fun loadThumb(img: ImageView, path: String) {
        img.tag = path
        thumbCache.get(path)?.let { img.setImageBitmap(it); return }
        thumbs.execute {
            val bmp = runCatching {
                val o = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(path, o)
                var sample = 1
                while (o.outWidth / (sample * 2) >= 96 && o.outHeight / (sample * 2) >= 96) sample *= 2
                BitmapFactory.decodeFile(path, BitmapFactory.Options().apply { inSampleSize = sample })
            }.getOrNull() ?: return@execute
            thumbCache.put(path, bmp)
            main.post { if (img.tag == path) img.setImageBitmap(bmp) }
        }
    }

    private fun openFile(f: File) {
        // Hand the file to another app through the media index (no file:// URIs on Android 7+).
        MediaScannerConnection.scanFile(this, arrayOf(f.path), null) { _, uri ->
            if (uri != null) main.post {
                runCatching { startActivity(Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)) }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // History and undo

    /** Undo a batch, then run [done] once the files that came back count as present again. */
    private fun undo(batch: Long, done: () -> Unit = {}) {
        val missing = gone.toList()
        background({
            val rep = Native.obj(Native.undo(batch))
            // Files of other batches, and any that could not be put back, stay gone.
            rep to missing.filter { File(it).exists() }
        }) { (rep, back) ->
            gone.removeAll(back.toSet())
            done()
            val skipped = rep.getJSONArray("skipped").length()
            Snackbar.make(window.decorView.findViewById(android.R.id.content), "Put back ${rep.getInt("restored")} files" + if (skipped > 0) " · $skipped could not be" else "", Snackbar.LENGTH_LONG).show()
            if (screen == "history") showHistory()
        }
    }

    private fun showHistory() {
        screen = "history"
        background({ Native.arr(Native.history()) }) { batches ->
            val col = column(20)
            col.addView(text("History", 24f, bold = true))
            if (batches.length() == 0) col.addView(text("Nothing done yet.", dim = true))
            for (i in 0 until batches.length()) {
                val b = batches.getJSONObject(i)
                val verb = when (b.getString("action")) { "move" -> "Moved"; "delete" -> "Deleted"; "trash" -> "Trashed"; else -> b.getString("action") }
                val state = b.getString("state")
                val date = DateFormat.getDateFormat(this).format(b.getLong("created") * 1000) + " " + DateFormat.getTimeFormat(this).format(b.getLong("created") * 1000)
                val views = mutableListOf<View>(
                    text("$verb ${b.getLong("ops_done")} files · ${size(b.getLong("bytes"))}", 16f, bold = true),
                    text(date + if (state == "undone") " · undone" else "", 13f, dim = true),
                )
                if (b.getString("action") == "move" && state != "undone") views.add(button("Undo", outlined = true) { undo(b.getLong("id")) })
                col.addView(card(*views.toTypedArray()))
            }
            col.addView(button("Back", outlined = true) { showHome() }.apply { (layoutParams as? LinearLayout.LayoutParams)?.topMargin = dp(16) })
            setContentView(ScrollView(this).apply { addView(col) })
        }
    }
}
