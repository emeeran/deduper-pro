import java.util.Properties

plugins {
    id("com.android.application")
}

// The app's version follows the workspace's (Cargo.toml).
val cargoVersion: String = rootDir.resolve("../Cargo.toml").readLines()
    .first { it.startsWith("version = ") }.substringAfter('"').substringBefore('"')
val versionParts = cargoVersion.split('.').map { it.toInt() }

android {
    namespace = "dev.deduper.android"
    compileSdk = 36
    ndkVersion = "29.0.14206865"

    defaultConfig {
        applicationId = "dev.deduper.android"
        minSdk = 26
        targetSdk = 36
        versionName = cargoVersion
        versionCode = versionParts[0] * 10000 + versionParts[1] * 100 + versionParts[2]
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // No release key yet: signed with the debug key, for installing by hand.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets["main"].jniLibs.directories.add(layout.buildDirectory.dir("rustJniLibs").get().asFile.path)
}

dependencies {
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.recyclerview:recyclerview:1.4.0")
    implementation("com.google.android.material:material:1.12.0")
}

// ---------------------------------------------------------------------------------------------
// The Rust core, built by cargo for each Android ABI with the NDK's compilers.

val abis = mapOf(
    "arm64-v8a" to "aarch64-linux-android",
    "x86_64" to "x86_64-linux-android",
)
val minApi = 26
val repoDir = rootDir.resolve("..")

fun ndkDir(): File {
    System.getenv("ANDROID_NDK_HOME")?.let { return File(it) }
    val props = Properties()
    rootDir.resolve("local.properties").takeIf { it.exists() }?.inputStream()?.use { props.load(it) }
    val sdk = props.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: System.getenv("ANDROID_SDK_ROOT")
        ?: error("Set ANDROID_HOME or sdk.dir in local.properties")
    return File(sdk, "ndk/${android.ndkVersion}")
}

val cargoTasks = abis.map { (abi, triple) ->
    tasks.register<Exec>("cargoBuild-$abi") {
        group = "rust"
        description = "Build libdeduper_android.so for $abi"
        val bin = ndkDir().resolve("toolchains/llvm/prebuilt/${if (System.getProperty("os.name").startsWith("Mac")) "darwin" else "linux"}-x86_64/bin")
        val clang = bin.resolve("$triple$minApi-clang").path
        val env = triple.uppercase().replace('-', '_')
        workingDir = repoDir
        environment("CC_${triple.replace('-', '_')}", clang)
        environment("AR_${triple.replace('-', '_')}", bin.resolve("llvm-ar").path)
        environment("CARGO_TARGET_${env}_LINKER", clang)
        commandLine("cargo", "build", "--release", "-p", "deduper-android", "--target", triple)
        inputs.dir(repoDir.resolve("crates"))
        inputs.file(repoDir.resolve("Cargo.lock"))
        val out = repoDir.resolve("target/$triple/release/libdeduper_android.so")
        val dest = layout.buildDirectory.file("rustJniLibs/$abi/libdeduper_android.so")
        outputs.file(dest)
        doLast { out.copyTo(dest.get().asFile, overwrite = true) }
    }
}

tasks.named("preBuild") { dependsOn(cargoTasks) }
