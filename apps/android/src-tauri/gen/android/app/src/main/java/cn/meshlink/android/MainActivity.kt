package cn.meshlink.android

import android.graphics.Color
import android.os.Bundle
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // 沉浸式（edge-to-edge）：状态栏与导航栏透明，内容画到它们下面，
    // 安全区由网页的 `env(safe-area-inset-*)` 让开。
    //
    // **样式固定成 light**：界面永远是浅色的（没做深色模式），
    // 让系统图标跟着系统主题走的话，深色系统下会变成深色图标压在浅色背景上 ——
    // 看不清。这里固定成「浅背景 + 深色图标」。
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
  }
}
