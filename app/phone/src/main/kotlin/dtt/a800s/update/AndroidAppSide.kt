package dtt.a800s.update

import android.app.ActivityManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.content.pm.Signature
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import androidx.core.net.toUri
import android.os.Build
import android.provider.Settings
import androidx.core.content.IntentCompat
import dtt.a800s.BuildConfig
import dtt.a800s.DttApp
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import java.io.File
import java.security.MessageDigest

/**
 * PackageManager and PackageInstaller for [Updates]. Targets: this app (its flavour and package),
 * and `<this package>.live` ("A800S live", which has no network of its own) when installed.
 */
class AndroidAppSide(private val context: Context) : AppSide {
    private val pm = context.packageManager

    override fun targets(): List<AppTarget> = buildList {
        add(AppTarget(BuildConfig.FLAVOR, context.packageName, BuildConfig.VERSION_CODE.toLong(), BuildConfig.VERSION_NAME, tr("DTT Dashcam app")))
        if (BuildConfig.FLAVOR == "full") {
            val live = context.packageName + ".live"
            installed(live)?.let { add(AppTarget("live", live, it.longVersionCode, it.versionName.orEmpty(), tr("A800S live"))) }
        }
    }

    private fun installed(pkg: String, flags: Int = 0): PackageInfo? = runCatching {
        if (Build.VERSION.SDK_INT >= 33) pm.getPackageInfo(pkg, PackageManager.PackageInfoFlags.of(flags.toLong()))
        else @Suppress("DEPRECATION") pm.getPackageInfo(pkg, flags)
    }.getOrNull()

    override fun inspect(apk: File): CertCheck.ApkFacts? {
        val flags = PackageManager.GET_SIGNING_CERTIFICATES
        val info = runCatching {
            if (Build.VERSION.SDK_INT >= 33) pm.getPackageArchiveInfo(apk.path, PackageManager.PackageInfoFlags.of(flags.toLong()))
            else @Suppress("DEPRECATION") pm.getPackageArchiveInfo(apk.path, flags)
        }.getOrNull() ?: return null
        val s = info.signingInfo ?: return CertCheck.ApkFacts(info.packageName, info.longVersionCode, emptyList(), false)
        val multiple = s.hasMultipleSigners()
        val history = if (multiple) s.apkContentsSigners else s.signingCertificateHistory
        return CertCheck.ApkFacts(info.packageName, info.longVersionCode, history.orEmpty().map(::sha256), multiple)
    }

    override fun installedCert(packageName: String): String? {
        val s = installed(packageName, PackageManager.GET_SIGNING_CERTIFICATES)?.signingInfo ?: return null
        if (s.hasMultipleSigners()) return null
        return s.signingCertificateHistory?.lastOrNull()?.let(::sha256)
    }

    override fun canInstall(): Boolean = pm.canRequestPackageInstalls()

    override fun foreground(): Boolean {
        val info = ActivityManager.RunningAppProcessInfo()
        ActivityManager.getMyMemoryState(info)
        return info.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
    }

    /**
     * A PackageInstaller session for [release]'s package. Android 12+ installs it without
     * asking (`USER_ACTION_NOT_REQUIRED` and the permission UPDATE_PACKAGES_WITHOUT_USER_ACTION)
     * when it is this app itself or a package this app installed before; it may still ask, and
     * older versions always do.
     */
    override fun install(apk: File, release: AppRelease) {
        val installer = pm.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(release.packageName)
            setSize(apk.length())
            if (Build.VERSION.SDK_INT >= 31) setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            if (Build.VERSION.SDK_INT >= 33) setPackageSource(PackageInstaller.PACKAGE_SOURCE_DOWNLOADED_FILE)
        }
        val id = installer.createSession(params)
        installer.openSession(id).use { session ->
            session.openWrite("base.apk", 0, apk.length()).use { out ->
                apk.inputStream().use { it.copyTo(out) }
                session.fsync(out)
            }
            val intent = Intent(context, AppInstallReceiver::class.java)
                .setAction(AppInstallReceiver.ACTION)
                .putExtra(AppInstallReceiver.EXTRA_PACKAGE, release.packageName)
            // Mutable: PackageInstaller adds the status extras to it.
            val flags = PendingIntent.FLAG_UPDATE_CURRENT or (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
            session.commit(PendingIntent.getBroadcast(context, id, intent, flags).intentSender)
        }
        AppLog.i(TAG, "install session $id for ${release.packageName} ${release.versionName}")
    }

    override fun installSessions(packageName: String): List<InstallSession> =
        runCatching { pm.packageInstaller.mySessions }.getOrDefault(emptyList())
            .filter { it.appPackageName == packageName }
            .map { InstallSession(it.sessionId, sealed = it.isSealed, active = it.isActive) }

    override fun abandonSession(id: Int) {
        runCatching { pm.packageInstaller.abandonSession(id) }.onFailure { AppLog.w(TAG, "session $id not abandoned", it) }
    }

    companion object {
        private const val TAG = "DttUpdates"

        fun sha256(sig: Signature): String = MessageDigest.getInstance("SHA-256").digest(sig.toByteArray()).joinToString("") { "%02x".format(it) }

        /** Android's "Install unknown apps" page for this app. */
        fun unknownSourcesIntent(context: Context): Intent =
            Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, "package:${context.packageName}".toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

        /** The default network: unmetered, metered or none, and whether Data Saver restricts this app. */
        fun netInfo(context: Context): NetInfo {
            val cm = context.getSystemService(ConnectivityManager::class.java)
            val caps = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
            val net = when {
                caps == null || !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) -> Net.NONE
                caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) ||
                    caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_TEMPORARILY_NOT_METERED) -> Net.UNMETERED
                else -> Net.METERED
            }
            val saver = cm.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED
            return NetInfo(net, saver)
        }
    }
}

/** PackageInstaller's answer for a session ([AndroidAppSide.install]). */
class AppInstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != ACTION) return
        val app = context.applicationContext as? DttApp ?: return
        val pkg = intent.getStringExtra(EXTRA_PACKAGE) ?: return
        val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
        val result = when (status) {
            PackageInstaller.STATUS_SUCCESS -> AppInstallResult.Success
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
                // On screen: open Android's question at once. Otherwise the notification carries it.
                if (confirm != null && app.container.appSide.foreground()) {
                    runCatching { context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
                }
                AppInstallResult.NeedsUser(confirm)
            }
            else -> AppInstallResult.Failed(status, intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE))
        }
        val job = app.container.updates.record.value.apps.firstOrNull { it.release.packageName == pkg }
        app.container.updates.onAppInstallResult(pkg, result)
        if (result == AppInstallResult.Success && pkg != context.packageName && job != null) {
            app.container.updateNotifications.appUpdated(pkg, job.release.versionName)
        }
    }

    companion object {
        const val ACTION = "dtt.a800s.action.INSTALL_RESULT"
        const val EXTRA_PACKAGE = "package"
    }
}

/** This app was updated (`MY_PACKAGE_REPLACED`, sent to the new version): "App updated to x". */
class AppReplacedReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val app = context.applicationContext as? DttApp ?: return
        val pending = app.container.updates.record.value.apps.any { it.release.packageName == context.packageName }
        app.container.updates.onReplaced(context.packageName, BuildConfig.VERSION_CODE.toLong())
        // Only for an update this app made (not a developer's reinstall).
        if (pending) app.container.updateNotifications.appUpdated(context.packageName, BuildConfig.VERSION_NAME)
    }
}
