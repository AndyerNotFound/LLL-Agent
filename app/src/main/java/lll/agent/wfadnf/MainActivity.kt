package lll.agent.wfadnf

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import lll.agent.wfadnf.ui.AgentHomeScreen
import lll.agent.wfadnf.ui.theme.LllAgentTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            LllAgentTheme {
                AgentHomeScreen()
            }
        }
    }
}
