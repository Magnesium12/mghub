package dev.mghub.app

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.util.Log
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ExperimentalGetImage
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import kotlinx.coroutines.delay

/**
 * Full-screen QR scanner used to join a pairing session. Decoding happens on
 * CameraX's analysis thread with ZXing; the detected text is handed to
 * [onScanned] (the pairing URI).
 */
@Composable
fun ScannerScreen(
    banner: String?,
    onBack: () -> Unit,
    onScanned: (String) -> Unit,
) {
    val context = LocalContext.current
    var granted by remember { mutableStateOf(hasCameraPermission(context)) }
    var cameraFailed by remember { mutableStateOf(false) }
    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { allowed -> granted = allowed }

    LaunchedEffect(Unit) {
        if (!granted) permissionLauncher.launch(Manifest.permission.CAMERA)
    }

    // Guard against firing the same QR on every camera frame; allow retrying
    // after an invalid code is rejected.
    var locked by remember { mutableStateOf(false) }
    val currentOnScanned by rememberUpdatedState(onScanned)
    LaunchedEffect(locked) {
        if (locked) {
            delay(UiConfig.SCANNER_LOCK_MS)
            locked = false
        }
    }
    BackHandler(onBack = onBack)

    Box(modifier = Modifier.fillMaxSize().background(Color.Black)) {
        if (granted && !cameraFailed) {
            CameraPreview(
                modifier = Modifier.fillMaxSize(),
                onError = { cameraFailed = true },
            ) { text ->
                if (!locked) {
                    locked = true
                    currentOnScanned(text)
                }
            }
        } else {
            Column(
                modifier = Modifier.align(Alignment.Center).padding(UiConfig.SCANNER_ERROR_PADDING),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                if (granted) {
                    Text(
                        text = "No usable camera was found. Go back and enter the pairing link " +
                            "or host:port instead.",
                        color = Color.White,
                        textAlign = TextAlign.Center,
                    )
                } else {
                    Text(
                        text = "Camera access is needed to scan a pairing QR code.",
                        color = Color.White,
                        textAlign = TextAlign.Center,
                    )
                    Spacer(Modifier.padding(UiConfig.SCANNER_HINT_SPACING))
                    Button(onClick = { permissionLauncher.launch(Manifest.permission.CAMERA) }) {
                        Text("Allow camera")
                    }
                }
            }
        }

        // Top bar and hint overlay.
        Column(modifier = Modifier.fillMaxSize()) {
            Row(
                modifier = Modifier.fillMaxWidth().padding(horizontal = UiConfig.SCANNER_BAR_PADDING, vertical = UiConfig.SCANNER_BAR_PADDING),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TextButton(onClick = onBack) {
                    Text("Back", color = Color.White)
                }
                Text(
                    text = "Scan pairing code",
                    color = Color.White,
                    modifier = Modifier.weight(1f),
                )
            }
            if (banner != null) ErrorBanner(banner)
            Spacer(Modifier.weight(1f))
            Text(
                text = "Point the camera at the QR code shown on the other device",
                color = Color.White,
                textAlign = TextAlign.Center,
                modifier = Modifier.fillMaxWidth().padding(UiConfig.SCANNER_HINT_PADDING),
            )
        }
    }
}

private fun hasCameraPermission(context: Context): Boolean =
    ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
        PackageManager.PERMISSION_GRANTED

@Composable
private fun CameraPreview(
    modifier: Modifier,
    onError: () -> Unit,
    onQr: (String) -> Unit,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val previewView = remember {
        PreviewView(context).apply { scaleType = PreviewView.ScaleType.FILL_CENTER }
    }
    val currentOnQr by rememberUpdatedState(onQr)

    AndroidView(factory = { previewView }, modifier = modifier)

    DisposableEffect(lifecycleOwner) {
        val providerFuture = ProcessCameraProvider.getInstance(context)
        val mainExecutor = ContextCompat.getMainExecutor(context)
        val analysisExecutor = java.util.concurrent.Executors.newSingleThreadExecutor()
        val disposed = java.util.concurrent.atomic.AtomicBoolean(false)
        var provider: ProcessCameraProvider? = null

        val listener = Runnable {
            if (disposed.get()) return@Runnable
            try {
                val cameraProvider = providerFuture.get()
                if (disposed.get()) return@Runnable
                provider = cameraProvider
                val preview = Preview.Builder().build().also {
                    it.setSurfaceProvider(previewView.surfaceProvider)
                }
                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
                    .build()
                analysis.setAnalyzer(analysisExecutor, QrAnalyzer { text -> currentOnQr(text) })
                cameraProvider.unbindAll()
                // Prefer the back camera, but fall back to the front one on
                // devices (or emulators) that only expose a single camera.
                val selector = if (cameraProvider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) {
                    CameraSelector.DEFAULT_BACK_CAMERA
                } else {
                    CameraSelector.DEFAULT_FRONT_CAMERA
                }
                cameraProvider.bindToLifecycle(
                    lifecycleOwner,
                    selector,
                    preview,
                    analysis,
                )
            } catch (e: Exception) {
                Log.w("mghub", "camera start failed", e)
                if (!disposed.get()) onError()
            }
        }
        providerFuture.addListener(listener, mainExecutor)

        onDispose {
            disposed.set(true)
            analysisExecutor.shutdown()
            runCatching { provider?.unbindAll() }
        }
    }
}

/** ZXing QR decoder fed with the Y (luminance) plane of each camera frame. */
private class QrAnalyzer(private val onResult: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val reader = MultiFormatReader().apply {
        setHints(
            mapOf(
                DecodeHintType.TRY_HARDER to true,
                DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
            ),
        )
    }

    @ExperimentalGetImage
    override fun analyze(image: ImageProxy) {
        try {
            if (image.image == null) return
            val plane = image.planes[0]
            val width = image.width
            val height = image.height
            val data = ByteArray(width * height)
            // Camera Y planes may include row padding; copy only real pixels.
            val buffer = plane.buffer.duplicate()
            buffer.rewind()
            val limit = buffer.limit()
            val rowStride = plane.rowStride
            for (y in 0 until height) {
                val start = y * rowStride
                if (start >= limit) break
                val copy = minOf(width, limit - start)
                buffer.position(start)
                buffer.get(data, y * width, copy)
            }
            val source = PlanarYUVLuminanceSource(data, width, height, 0, 0, width, height, false)
            val bitmap = BinaryBitmap(HybridBinarizer(source))
            try {
                val result = reader.decodeWithState(bitmap)
                onResult(result.text)
            } catch (_: ReaderException) {
                // No QR code in this frame.
            } finally {
                reader.reset()
            }
        } catch (_: Throwable) {
            // Ignore malformed frames.
        } finally {
            image.close()
        }
    }
}
