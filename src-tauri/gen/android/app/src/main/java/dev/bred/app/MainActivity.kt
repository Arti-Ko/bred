package dev.bred.app

import android.os.Bundle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  private external fun initNetwork(application: android.content.Context)

  override fun onCreate(savedInstanceState: Bundle?) {
    System.loadLibrary("bred_lib")
    initNetwork(applicationContext)
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
  }
}
