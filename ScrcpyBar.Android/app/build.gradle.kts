import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.scrcpybar.companion"
    compileSdk = 35
    // 34.0.0 is the revision available in the Android SDK in this environment;
    // compileSdk 35 with build-tools 34 is valid.
    buildToolsVersion = "34.0.0"

    defaultConfig {
        applicationId = "com.scrcpybar.companion"
        minSdk = 24
        targetSdk = 35
        versionCode = 4
        versionName = "1.0.0"

        buildConfigField("int", "DEFAULT_PORT", "38080")
        buildConfigField("String", "API_VERSION", "\"1\"")
    }

    // Keystore passwords come from gradle properties or env vars, never from source.
    // A local debug.keystore works without them: IDEs/CI pass the standard debug
    // password via -Pandroid.debugKeystore.* or environment.
    val keystoreFile = rootProject.file("debug.keystore")
    val keystorePass: String? = (project.findProperty("android.debugKeystore.password") as? String)
        ?: System.getenv("SCRCPYBAR_KEYSTORE_PASSWORD")
    val signingKeyPass: String? = (project.findProperty("android.debugKeystore.keyPassword") as? String)
        ?: System.getenv("SCRCPYBAR_KEY_PASSWORD")
    signingConfigs {
        create("sharedDebug") {
            storeFile = keystoreFile
            storePassword = keystorePass
            keyAlias = (project.findProperty("android.debugKeystore.alias") as? String)
                ?: System.getenv("SCRCPYBAR_KEY_ALIAS")
                ?: "scrcpybar-debug"
            keyPassword = signingKeyPass
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("sharedDebug")
        }
        release {
            isMinifyEnabled = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        viewBinding = true
        buildConfig = true
    }

    testOptions {
        unitTests {
            isReturnDefaultValues = true
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.constraintlayout:constraintlayout:2.1.4")

    testImplementation("junit:junit:4.13.2")
    // Real org.json shadows the android.jar stub so the router can be exercised off-device.
    testImplementation("org.json:json:20231013")
}