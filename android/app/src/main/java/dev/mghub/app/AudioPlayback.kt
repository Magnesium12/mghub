package dev.mghub.app

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.mghub_ffi.MediaListener

/**
 * Plays decoded PCM16 audio frames from incoming streams with one streaming
 * [AudioTrack] per stream. Frames are queued so the core callback never blocks
 * on the audio device.
 */
internal object AudioPlayback : MediaListener {
    private class Track(
        val audioTrack: AudioTrack,
        val queue: LinkedBlockingQueue<ByteArray>,
        val sampleRate: Int,
        val channels: Int,
    ) {
        val closed = AtomicBoolean(false)
    }

    /** Guards track lookup/creation so concurrent stream callbacks agree. */
    private val lock = Any()
    private val tracks = HashMap<String, Track>()

    override fun onAudioFrame(
        streamId: String,
        pcm: ByteArray,
        sampleRate: UInt,
        channels: UByte,
    ) {
        if (pcm.isEmpty() || sampleRate == 0u || channels == 0.toUByte()) return
        val rate = sampleRate.toInt()
        val channelCount = channels.toInt()
        var replaced: Track? = null
        val track = synchronized(lock) {
            val existing = tracks[streamId]
            if (existing != null && existing.sampleRate == rate && existing.channels == channelCount) {
                existing
            } else {
                if (existing != null) {
                    tracks.remove(streamId)
                    replaced = existing
                }
                val created = createTrack(streamId, rate, channelCount)
                if (created != null) {
                    tracks[streamId] = created
                }
                created
            }
        }
        replaced?.let(::retire)
        if (track == null) return
        if (track.closed.get()) return
        track.queue.offer(pcm)
    }

    override fun onVideoFrame(streamId: String, jpeg: ByteArray, width: UInt, height: UInt) {
        // Screen rendering is not part of the Android M5 scope; JPEG frames
        // are intentionally dropped without blocking the receive task.
    }

    /** Stop tracks for streams that are no longer pending or active. */
    fun retain(liveStreamIds: Set<String>) {
        val removed = synchronized(lock) {
            val staleIds = tracks.keys.filter { it !in liveStreamIds }
            staleIds.mapNotNull { tracks.remove(it) }
        }
        removed.forEach(::retire)
    }

    fun stopAll() {
        val removed = synchronized(lock) {
            val all = tracks.values.toList()
            tracks.clear()
            all
        }
        removed.forEach(::retire)
    }

    /** Mark a track closed and clear its queue; its worker releases the device. */
    private fun retire(track: Track) {
        track.closed.set(true)
        track.queue.clear()
        runCatching { track.audioTrack.pause() }
        runCatching { track.audioTrack.flush() }
    }

    @Suppress("MissingPermission")
    private fun createTrack(streamId: String, sampleRate: Int, channels: Int): Track? {
        val channelMask = when (channels) {
            1 -> AudioFormat.CHANNEL_OUT_MONO
            2 -> AudioFormat.CHANNEL_OUT_STEREO
            else -> return null
        }
        val minBuffer = AudioTrack.getMinBufferSize(
            sampleRate,
            channelMask,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuffer <= 0) return null
        val frameBytes = AppConfig.AUDIO_SAMPLES_PER_FRAME * channels * AppConfig.AUDIO_BYTES_PER_SAMPLE
        val bufferSize = maxOf(minBuffer, frameBytes * AppConfig.CAPTURE_BUFFER_FRAMES)
        val attributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val format = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(sampleRate)
            .setChannelMask(channelMask)
            .build()
        val audioTrack = runCatching {
            AudioTrack.Builder()
                .setAudioAttributes(attributes)
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufferSize)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build()
        }.getOrNull() ?: return null
        if (audioTrack.state != AudioTrack.STATE_INITIALIZED) {
            runCatching { audioTrack.release() }
            return null
        }
        val queue = LinkedBlockingQueue<ByteArray>(AppConfig.PLAYBACK_QUEUE_FRAMES)
        val track = Track(audioTrack, queue, sampleRate, channels)
        val worker = Thread({
            try {
                audioTrack.play()
                while (!track.closed.get()) {
                    val chunk = queue.poll(AppConfig.AUDIO_PLAYBACK_POLL_MS, TimeUnit.MILLISECONDS)
                        ?: continue
                    if (track.closed.get()) break
                    if (chunk.isEmpty()) continue
                    val written = audioTrack.write(
                        chunk,
                        0,
                        chunk.size,
                        AudioTrack.WRITE_BLOCKING,
                    )
                    if (written < 0) break
                }
            } catch (_: Throwable) {
                // Device errors end playback for this stream; the core stream
                // lifecycle remains independent.
            } finally {
                track.closed.set(true)
                synchronized(lock) {
                    if (tracks[streamId] === track) tracks.remove(streamId)
                }
                track.queue.clear()
                runCatching { audioTrack.pause() }
                runCatching { audioTrack.flush() }
                runCatching { audioTrack.release() }
            }
        }, "mghub-playback-${streamId.take(8)}")
        if (runCatching { worker.start() }.isFailure) {
            track.closed.set(true)
            track.queue.clear()
            runCatching { audioTrack.release() }
            return null
        }
        return track
    }
}
