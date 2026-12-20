// Kotlin JVM PowerSync client for the Meissa sync experiment.
// Same stdin/stdout protocol as the Rust client:
//   say <text> | burst <n> <tag> | ping <n> <interval_ms> | offline | online | count | quit
// Events: READY, ROW, LAT, COUNT, STATUS, DONE, ERR.

import com.powersync.DatabaseDriverFactory
import com.powersync.PowerSyncDatabase
import com.powersync.connectors.PowerSyncBackendConnector
import com.powersync.connectors.PowerSyncCredentials
import com.powersync.db.schema.Column
import com.powersync.db.schema.Schema
import com.powersync.db.schema.Table
import com.powersync.sync.SyncOptions
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*
import java.io.File
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.time.Instant
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds

fun arg(args: Array<String>, name: String, env: String): String =
    args.indexOf(name).takeIf { it >= 0 }?.let { args.getOrNull(it + 1) }
        ?: System.getenv(env)
        ?: error("missing $name / $env")

fun uuidV7(): String {
    val rnd = SecureRandom()
    val b = ByteArray(16).also { rnd.nextBytes(it) }
    val ms = System.currentTimeMillis()
    for (i in 0 until 6) b[i] = (ms shr (8 * (5 - i))).toByte()
    b[6] = ((b[6].toInt() and 0x0f) or 0x70).toByte()
    b[8] = ((b[8].toInt() and 0x3f) or 0x80).toByte()
    val bb = ByteBuffer.wrap(b)
    return UUID(bb.long, bb.long).toString()
}

val http: HttpClient = HttpClient.newHttpClient()

class Connector(private val backend: String, private val user: String) : PowerSyncBackendConnector() {
    override suspend fun fetchCredentials(): PowerSyncCredentials = withContext(Dispatchers.IO) {
        val res = http.send(
            HttpRequest.newBuilder(URI("$backend/token?user=$user")).GET().build(),
            HttpResponse.BodyHandlers.ofString(),
        )
        check(res.statusCode() == 200) { "token: ${res.statusCode()} ${res.body()}" }
        val j = Json.parseToJsonElement(res.body()).jsonObject
        PowerSyncCredentials(endpoint = j["endpoint"]!!.jsonPrimitive.content, token = j["token"]!!.jsonPrimitive.content)
    }

    // Send whole batches, not one request per local write.
    override suspend fun uploadData(database: PowerSyncDatabase) {
        while (true) {
            val batch = database.getCrudBatch(500) ?: return
            val ops = buildJsonArray {
                for (e in batch.crud) add(buildJsonObject {
                    put("op", e.op.name)
                    put("table", e.table)
                    put("id", e.id)
                    e.opData?.let { d -> put("data", buildJsonObject { d.forEach { (k, v) -> put(k, v) } }) }
                })
            }
            val token = fetchCredentials().token
            val res = withContext(Dispatchers.IO) {
                http.send(
                    HttpRequest.newBuilder(URI("$backend/upload"))
                        .header("Authorization", "Bearer $token")
                        .header("Content-Type", "application/json")
                        .POST(HttpRequest.BodyPublishers.ofString(buildJsonObject { put("batch", ops) }.toString()))
                        .build(),
                    HttpResponse.BodyHandlers.ofString(),
                )
            }
            if (res.statusCode() !in 200..299) error("upload failed: ${res.statusCode()} ${res.body()}")
            batch.complete(null)
            if (!batch.hasMore) return
        }
    }
}

data class Rec(val id: String, val type: String, val data: String, val serverSeq: Long?)

fun emit(s: String) { println(s); System.out.flush() }

fun main(args: Array<String>) = runBlocking {
    val name = arg(args, "--name", "CLIENT_NAME")
    val dbPath = File(arg(args, "--db", "CLIENT_DB")).absoluteFile
    val user = arg(args, "--user", "MEISSA_TEST_USER")
    val backend = arg(args, "--backend", "MEISSA_BACKEND_URL")

    val schema = Schema(
        listOf(
            Table(
                "exp_sync_records",
                listOf(
                    Column.text("author_id"), Column.text("dialog_id"), Column.text("type"),
                    Column.text("data"), Column.text("created_at"), Column.integer("server_seq"),
                ),
            ),
        ),
    )
    dbPath.parentFile.mkdirs()
    val db = PowerSyncDatabase(DatabaseDriverFactory(), schema, dbPath.name, this, null, dbPath.parent)
    val connector = Connector(backend, user)
    val options = SyncOptions(crudThrottle = 0.milliseconds)
    db.connect(connector, options)

    launch {
        val seen = HashSet<String>()
        db.watch(
            "SELECT id, type, data, server_seq FROM exp_sync_records ORDER BY created_at, id",
            throttleMs = 0,
        ) { Rec(it.getString(0)!!, it.getString(1)!!, it.getString(2)!!, it.getLong(3)) }
            .collect { rows ->
                val seenAt = System.currentTimeMillis()
                for (r in rows) {
                    if (!seen.add(r.id)) continue
                    emit("ROW ${r.id} ${r.type} ${r.serverSeq ?: "-"} ${r.data}")
                    val d = runCatching { Json.parseToJsonElement(r.data).jsonObject }.getOrNull() ?: continue
                    val src = d["src"]?.jsonPrimitive?.contentOrNull
                    val sent = d["sent_ms"]?.jsonPrimitive?.longOrNull
                    if (src != null && src != name && sent != null) emit("LAT ${r.id} ${maxOf(0, seenAt - sent)}")
                }
            }
    }
    launch {
        db.currentStatus.asFlow()
            .map { "STATUS connected=${it.connected} uploading=${it.uploading} downloading=${it.downloading}" +
                (it.anyError?.let { e -> " error=$e" } ?: "") }
            .distinctUntilChanged()
            .collect { emit(it) }
    }

    suspend fun insert(data: JsonObject) {
        val d = if ("src" in data) data else JsonObject(data + ("src" to JsonPrimitive(name)))
        db.execute(
            "INSERT INTO exp_sync_records (id, author_id, dialog_id, type, data, created_at) VALUES (?, ?, NULL, 'message', ?, ?)",
            listOf(uuidV7(), user, d.toString(), Instant.now().toString()),
        )
    }

    emit("READY $name")
    val stdin = System.`in`.bufferedReader()
    while (true) {
        val line = withContext(Dispatchers.IO) { stdin.readLine() }?.trim() ?: break
        val cmd = line.substringBefore(' ')
        val rest = line.substringAfter(' ', "")
        try {
            when (cmd) {
                "say" -> insert(buildJsonObject { put("text", rest) })
                "burst" -> {
                    val n = rest.substringBefore(' ').toIntOrNull() ?: 0
                    val tag = rest.substringAfter(' ', "b")
                    repeat(n) { i -> insert(buildJsonObject { put("text", "$tag-$name-$i"); put("src", name) }) }
                }
                "ping" -> {
                    val n = rest.substringBefore(' ').toIntOrNull() ?: 10
                    val gap = rest.substringAfter(' ', "500").toLongOrNull() ?: 500
                    repeat(n) { i ->
                        insert(buildJsonObject {
                            put("text", "ping-$i"); put("src", name); put("sent_ms", System.currentTimeMillis())
                        })
                        delay(gap)
                    }
                    emit("DONE ping $n")
                }
                "offline" -> db.disconnect()
                "online" -> db.connect(connector, options)
                "count" -> {
                    val (n, d) = db.get("SELECT count(*), count(DISTINCT id) FROM exp_sync_records") { it.getLong(0)!! to it.getLong(1)!! }
                    emit("COUNT $n $d")
                }
                "quit" -> break
                "" -> {}
                else -> emit("ERR unknown command $cmd")
            }
        } catch (e: Exception) {
            emit("ERR ${e::class.simpleName}: ${e.message}")
        }
    }
    db.close()
    System.exit(0)
}
