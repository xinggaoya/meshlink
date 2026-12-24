package cn.meshlink.vpn

import android.app.Activity
import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.util.Log

/**
 * 单独拉起 VPN 授权的入口。
 *
 * 正常流程是 App 里的 `VpnPlugin.vpn_prepare` 弹框；这个 Activity 只是为了
 * 在没有 webview 的情况下也能验证授权流程：
 *
 * ```bash
 * adb shell am start -n cn.meshlink.android/cn.meshlink.vpn.MainActivity
 * ```
 *
 * 结果打在 logcat 的 `MeshVpnMainActivity` 标签下。
 */
class MainActivity : Activity() {

    companion object {
        const val TAG = "MeshVpnMainActivity"
        private const val REQUEST_CODE = 1001
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val intent = VpnService.prepare(this)
        if (intent == null) {
            Log.i(TAG, "已经授权过了")
            finish()
            return
        }
        Log.i(TAG, "请求 VPN 授权")
        startActivityForResult(intent, REQUEST_CODE)
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_CODE) {
            Log.i(TAG, "授权结果: ${if (resultCode == RESULT_OK) "同意" else "拒绝"}")
        }
        finish()
    }
}
