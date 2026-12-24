package cn.meshlink.installer

import android.app.Activity
import android.content.Intent
import android.util.Log
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File

/** 安装参数：APK 的绝对路径。 */
@InvokeArg
internal class InstallArgs {
    lateinit var path: String
}

/**
 * Rust ↔ Kotlin 的桥。
 *
 * Rust 侧通过 `run_mobile_plugin` 调用这里的 `@Command` 方法。
 * 类名和包名必须和 Rust 侧 `register_android_plugin("cn.meshlink.installer", "InstallerPlugin")` 对上。
 */
@TauriPlugin
class InstallerPlugin(private val activity: Activity) : Plugin(activity) {

    companion object {
        const val TAG = "MeshlinkInstaller"
    }

    /**
     * 起系统的安装界面装这个 APK。
     *
     * 用 `ACTION_VIEW` + `application/vnd.android.package-archive`：
     * 系统会弹出「安装应用」的界面，用户在那边点确认 —— **不由我们替用户决定**。
     *
     * APK 用 `content://` 给（`FileProvider`）：
     * API 24 起 `file://` 跨应用会抛 `FileUriExposedException`。
     * 授权名 `${applicationId}.fileprovider` 与 app manifest 里声明的一致。
     */
    @Command
    fun install_apk(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(InstallArgs::class.java)
            val file = File(args.path)
            if (!file.exists()) {
                invoke.reject("找不到安装包：${args.path}")
                return
            }
            val uri = FileProvider.getUriForFile(
                activity,
                "${activity.packageName}.fileprovider",
                file,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            Log.i(TAG, "install_apk: 起系统安装界面（${file.name}）")
            activity.startActivity(intent)
            val ret = JSObject()
            ret.put("ok", true)
            invoke.resolve(ret)
        } catch (e: Exception) {
            Log.e(TAG, "install_apk 失败", e)
            invoke.reject(e.message ?: "起系统安装界面失败")
        }
    }

    /** 探活：Rust 侧用它确认 Kotlin 侧这个类在。 */
    @Command
    fun ping(invoke: Invoke) {
        val ret = JSObject()
        ret.put("ok", true)
        invoke.resolve(ret)
    }
}
