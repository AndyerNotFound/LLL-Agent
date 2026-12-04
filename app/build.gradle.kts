import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile
import java.io.FileInputStream
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("io.gitlab.arturbosch.detekt")
}

// ---------------------------------------------------------------------------
// detekt 只开「抓死代码」那五条规则（未使用的 import / 形参 / 私有类 / 私有函数 /
// 私有属性），配置见 config/detekt/detekt.yml。重构前那批「只被测试调用」的函数、
// 零引用的 84 行文件、8 个未使用 import 全是靠人眼发现的，静态分析能在 CI 里挡住。
//
// 不 buildUponDefaultConfig：命名 / 格式 / 复杂度那些规则一次会冒出上百条与本次
// 重构无关的噪音，混在一起就没人看了。代价是配置必须写全 —— detekt 对配置里
// 没提到的规则视为**激活**，只写那五条等于把两百多条规则全打开。
//
// 这五条都不需要类型解析，所以跑的是不带 classpath 的 :app:detekt（见 ci.yml），
// 不依赖编译产物，几秒钟出结果。
// ---------------------------------------------------------------------------
detekt {
    buildUponDefaultConfig = false
    config.setFrom(files("$rootDir/config/detekt/detekt.yml"))
    source.setFrom(files("src/main/java", "src/test/java"))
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

    lint {
        // lifecycle 的 NullSafeMutableLiveData 检测器会让 lint 直接崩：
        // IncompatibleClassChangeError「Found class ...KaCallableMemberCall, but interface was expected」。
        // 升 compose-bom 2025.09.01 之后 androidx.lifecycle 被连带抬高，它带来的 lifecycle-lint
        // 跟 AGP 8.7.3 自带的 Kotlin analysis API 版本对不上 —— 工具链不匹配，不是我们代码的问题。
        // 本工程是纯 Compose + State，一处 LiveData 都没有，这条检测器本来也扫不出东西。
        // 真正的修法是升 AGP（让 lint 的 analysis API 跟上），那属于结构性升级，另开单。
        disable.add("NullSafeMutableLiveData")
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
        compose = true
    }
}

tasks.withType<KotlinCompile>().configureEach {
    compilerOptions.jvmTarget.set(JvmTarget.JVM_17)
}

// ---------------------------------------------------------------------------
// Robolectric 运行时需要 android-all 这颗 140MB 级的 jar，默认在测试启动时才去
// repo1.maven.org 裸连下载。CI 上这条路会撞 429（Server returned HTTP response
// code: 429），一撞就是整批 Compose UI 测试挂在环境初始化阶段，看起来像代码坏了。
//
// Robolectric 自己有 robolectric.dependency.repo.url 这个开关，
// 指到 Maven Central 的 Google 官方镜像即可，不需要我们手动搬运 jar。
// 本地开发时想用官方源，加 -ProbolectricRepo=https://repo1.maven.org/maven2 覆盖。
// ---------------------------------------------------------------------------
val robolectricRepo: String = providers.gradleProperty("robolectricRepo")
    .getOrElse("https://maven-central.storage-download.googleapis.com/maven2")

// 测试结果必须来自这次真实的执行：命中构建缓存或判定 UP-TO-DATE 时，
// 日志里只会有一句 BUILD SUCCESSFUL，看不出用例到底跑没跑。
tasks.withType<Test>().configureEach {
    outputs.upToDateWhen { false }
    outputs.cacheIf { false }
    systemProperty("robolectric.dependency.repo.url", robolectricRepo)
}

dependencies {
    // 2025.09.01 → material3 1.4.0 / compose 1.9.2。
    // 必须到 material3 1.4.0：ModalBottomSheet 的 sheetGesturesEnabled
    // （禁掉下拉关闭）是 1.4.0 才有的参数，1.3.1 没有。
    val composeBom = platform("androidx.compose:compose-bom:2025.09.01")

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
