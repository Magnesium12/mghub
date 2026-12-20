package dev.mghub.app

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.projection.MediaProjection
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.mghub_ffi.MghubNode
import uniffi.mghub_ffi.StreamKind

/**
 * One outgoing audio-cast capture session. It starts a core audio stream to
 * the chosen peer and reads device playback (MediaProjection audio capture)
 * into 20 ms PCM16 frames pushed to the core encoder.
 *
 * Consent is enforced by the activity: [start] is only called after both the
 * user granted MediaProjection consent for this cast and RECORD_AUDIO.
 */
internal class AudioCastSession(
    private val node: MghubNode,
    private val deviceId: String,
    private val projection: MediaProjection,
    private val onFailure: (String) -> Unit,
) {
    private val stopped = AtomicBoolean(false)
    private val failureReported = AtomicBoolean(false)
    /** Guards [record] and [worker] transitions between start and stop. */
    private val lifecycleLock = Any()

    @Volatile
    var streamId: String? = null
        private set

    private var record: AudioRecord? = null
    private var worker: Thread? = null

    suspend fun start() {
        if (stopped.get()) return
        val id = node.startStream(
            deviceId,
            StreamKind.AUDIO,
            AppConfig.AUDIO_CHANNELS.toUByte(),
            AppConfig.AUDIO_SAMPLE_RATE.toUInt(),
            null,
            null,
        )
        streamId = id
        if (stopped.get()) {
            runCatching { node.stopStream(id) }
            return
        }

        val audioRecord = try {
            buildRecord()
        } catch (t: Throwable) {
            runCatching { node.stopStream(id) }
            if (!stopped.get()) {
                notifyFailure(t.message ?: "Audio playback capture unavailable")
            }
            return
        }

        var failure: Throwable? = null
        val started = synchronized(lifecycleLock) {
            if (stopped.get()) {
                runCatching { audioRecord.release() }
                false
            } else {
                try {
                    audioRecord.startRecording()
                    if (audioRecord.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
                        throw IllegalStateException("Audio playback capture could not start")
                    }
                    val captureThread = Thread(
                        { captureLoop(audioRecord, id) },
                        "mghub-audio-capture",
                    )
                    record = audioRecord
                    worker = captureThread
                    // Start while holding the lock so stop() either runs
                    // before capture begins or sees a running worker.
                    captureThread.start()
                    true
                } catch (t: Throwable) {
                    record = null
                    worker = null
                    runCatching { audioRecord.stop() }
                    runCatching { audioRecord.release() }
                    failure = t
                    false
                }
            }
        }
        if (started) return

        runCatching { node.stopStream(id) }
        if (stopped.get()) return
        failure?.let { t ->
            notifyFailure(t.message ?: "Audio playback capture unavailable")
        }
    }

    /** Stop capture and ask the core to end the stream. Safe to call repeatedly. */
    fun stop() {
        if (!stopped.compareAndSet(false, true)) return
        val currentRecord = synchronized(lifecycleLock) { record }
        runCatching { currentRecord?.stop() }
        streamId?.let { id -> runCatching { node.stopStream(id) } }
    }

    @SuppressLint("MissingPermission")
    private fun buildRecord(): AudioRecord {
        val captureConfig = AudioPlaybackCaptureConfiguration.Builder(projection)
            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
            .addMatchingUsage(AudioAttributes.USAGE_GAME)
            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
            .build()
        val format = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(AppConfig.AUDIO_SAMPLE_RATE)
            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
            .build()
        val minBuffer = AudioRecord.getMinBufferSize(
            AppConfig.AUDIO_SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        val bufferSize = maxOf(
            minBuffer,
            AppConfig.AUDIO_FRAME_BYTES * AppConfig.CAPTURE_BUFFER_FRAMES,
        )
        return AudioRecord.Builder()
            .setAudioFormat(format)
            .setBufferSizeInBytes(bufferSize)
            .setAudioPlaybackCaptureConfig(captureConfig)
            .build()
    }

    private fun captureLoop(audioRecord: AudioRecord, id: String) {
        val buffer = ByteArray(AppConfig.AUDIO_FRAME_BYTES)
        try {
            while (!stopped.get()) {
                val read = try {
                    audioRecord.read(buffer, 0, buffer.size, AudioRecord.READ_BLOCKING)
                } catch (t: Throwable) {
                    if (!stopped.get()) {
                        notifyFailure("Audio capture failed: ${t.message ?: "read error"}")
                    }
                    break
                }
                if (read > 0) {
                    // The core rejects frames until the peer has accepted the
                    // stream; those early frames are intentionally dropped.
                    val frame = if (read == buffer.size) buffer.copyOf() else buffer.copyOf(read)
                    runCatching { node.pushAudioFrame(id, frame) }
                } else if (read < 0) {
                    if (!stopped.get()) notifyFailure("Audio capture failed ($read)")
                    break
                }
            }
        } finally {
            runCatching { audioRecord.stop() }
            runCatching { audioRecord.release() }
            synchronized(lifecycleLock) {
                if (record === audioRecord) record = null
                if (worker === Thread.currentThread()) worker = null
            }
        }
    }

    private fun notifyFailure(message: String) {
        if (failureReported.compareAndSet(false, true)) onFailure(message)
    }
}
