import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile
import java.io.FileInputStream
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

// ---------------------------------------------------------------------------
// 签名信息从 local.properties 读（CI 里由 SIGNING_CONFIG secret 写入，
// 本地开发时手动建一份，两个文件都不要提交）。
//   storeFile=app.key
//   storePassword=***
//   keyAlias=***
//   keyPassword=***
// ---------------------------------------------------------------------------
val signingProps = Properties().apply {
    val file = rootProject.file("local.properties")
    if (file.exists()) FileInputStream(file).use { load(it) }
}

/** storeFile 既可能是 app.key 这种相对 app 模块的路径，也可能是仓库根目录的相对路径 */
fun resolveStoreFile(value: String): File =
    file(value).takeIf { it.exists() } ?: rootProject.file(value)

val releaseStoreFile: File? = signingProps.getProperty("storeFile")
    ?.let { resolveStoreFile(it) }
    ?.takeIf { it.exists() }
val releaseStorePassword: String? = signingProps.getProperty("storePassword")
val releaseKeyAlias: String? = signingProps.getProperty("keyAlias")
val releaseKeyPassword: String? = signingProps.getProperty("keyPassword")
val hasReleaseSigning = releaseStoreFile != null &&
    !releaseStorePassword.isNullOrEmpty() &&
    !releaseKeyAlias.isNullOrEmpty() &&
    !releaseKeyPassword.isNullOrEmpty()

// canary 构建用 CI 的 run number 递进版本号，本地构建保持干净版本
val canaryRun: Int? = providers.gradleProperty("canaryRun").orNull?.toIntOrNull()

android {
    namespace = "lll.agent.wfadnf"
    compileSdk = 35

    defaultConfig {
        applicationId = "lll.agent.wfadnf.inputbardemo"
        minSdk = 26
        targetSdk = 35
        versionCode = canaryRun?.let { 1000 + it } ?: 1
        versionName = canaryRun?.let { "0.1.0-canary.$it" } ?: "0.1.0"
        resourceConfigurations += listOf("zh", "en")
    }

    testOptions {
        unitTests {
            // Robolectric 需要读取合并后的资源，才能解析字符串和主题
            isIncludeAndroidResources = true
            all {
                it.testLogging {
                    events("passed", "failed", "skipped")
                }
            }
        }
    }

    signingConfigs {
        create("release") {
            if (hasReleaseSigning) {
                storeFile = releaseStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            isShrinkResources = false
            signingConfig = signingConfigs.getByName("release")
        }
        debug {
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        // XML 输入页暂时保留作回滚；新输入栏由 Compose 承载。
        viewBinding = true
        compose = true
    }
}

tasks.withType<KotlinCompile>().configureEach {
    compilerOptions.jvmTarget.set(JvmTarget.JVM_17)
}

// ---------------------------------------------------------------------------
// Robolectric 运行时需要 android-all 这颗 140MB 级的 jar，默认是测试启动时自己
// 去 Maven Central 裸连下载。CI 上这条路会撞 429（Server returned HTTP response
// code: 429），一撞就是整批 Compose UI 测试挂在环境初始化阶段，看起来像代码坏了。
//
// 这里改成让 Gradle 提前把它当普通依赖解析下来（走镜像仓库 + 本地缓存），
// 复制到一个扁平目录，再用 robolectric.dependency.dir 指过去，
// 测试阶段就完全不碰网络了。
//
// 两颗 jar 都要：
//   sdk 34 —— 测试里 @Config(sdk = [34]) 的运行时 jar
//   sdk 35 —— compileSdk，AndroidTestEnvironment 会额外读它做资源校验
// 升级 robolectric 时，这里的两串版本号要跟着对应版本的 DefaultSdkProvider 走。
// ---------------------------------------------------------------------------
val robolectricSdkJars = mapOf(
    34 to "14-robolectric-10818077-i7",
    35 to "15-robolectric-12650502-i7",
)

val robolectricDeps = configurations.create("robolectricDeps") {
    isCanBeConsumed = false
    isCanBeResolved = true
    isTransitive = false
}

dependencies {
    // 文件名必须保持 Maven 原样（android-all-instrumented-<version>.jar），
    // Robolectric 的 LocalDependencyResolver 是按 artifactId-version.type 拼路径找的。
    robolectricSdkJars.values.forEach { version ->
        add(robolectricDeps.name, "org.robolectric:android-all-instrumented:$version")
    }
}

val robolectricDepsDir = layout.buildDirectory.dir("robolectric-deps")

val prefetchRobolectricDeps = tasks.register<Copy>("prefetchRobolectricDeps") {
    group = "verification"
    description = "把 Robolectric 的 android-all jar 提前解析到本地，测试阶段不再联网下载"
    from(robolectricDeps)
    into(robolectricDepsDir)
}

// 测试结果必须来自这次真实的执行：命中构建缓存或判定 UP-TO-DATE 时，
// 日志里只会有一句 BUILD SUCCESSFUL，看不出用例到底跑没跑。
tasks.withType<Test>().configureEach {
    outputs.upToDateWhen { false }
    outputs.cacheIf { false }
    dependsOn(prefetchRobolectricDeps)
    systemProperty("robolectric.dependency.dir", robolectricDepsDir.get().asFile.absolutePath)
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.12.01")

    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.core:core:1.13.1")
    implementation("com.google.android.material:material:1.12.0")

    implementation(composeBom)
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")

    debugImplementation(composeBom)
    debugImplementation("androidx.compose.ui:ui-tooling")
    debugImplementation("androidx.compose.ui:ui-test-manifest")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.robolectric:robolectric:4.14.1")
    testImplementation("androidx.test.ext:junit:1.2.1")
    testImplementation(composeBom)
    testImplementation("androidx.compose.ui:ui-test-junit4")
    testImplementation("androidx.compose.ui:ui-test-manifest")
}

// 没有签名密钥时（本地 clone 直接跑），release 会产出装不上的未签名包，
// 这里把该情况显式说出来，而不是等到 install 时才莫名其妙失败。
gradle.taskGraph.whenReady {
    if (allTasks.any { it.name == "assembleRelease" || it.name == "bundleRelease" } && !hasReleaseSigning) {
        logger.warn("[LLL-Agent] local.properties 里没有完整的签名配置，release 包将是未签名的。")
    }
}
