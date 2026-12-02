// 根工程只声明插件版本；真正的 Android 应用在 :app 模块。
// 仓库根目录的 src/main/java 仍然由 build.sh / CI 用 javac 直接编译，
// 与 Gradle 互不干扰。
plugins {
    id("com.android.application") version "8.7.3" apply false
    id("org.jetbrains.kotlin.android") version "2.1.20" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.1.20" apply false
}
