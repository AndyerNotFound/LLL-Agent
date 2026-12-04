// 根工程只声明插件版本；这个分支只有 :app 一个模块，内容是输入栏 Demo。
plugins {
    id("com.android.application") version "8.7.3" apply false
    id("org.jetbrains.kotlin.android") version "2.1.20" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.1.20" apply false
    id("io.gitlab.arturbosch.detekt") version "1.23.7" apply false
}
