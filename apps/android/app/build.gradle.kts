plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.sout.app"
    compileSdk = 34
    // Pinned to the NDK GitHub's Ubuntu runners preinstall, so CI
    // builds the native module without downloading a toolchain.
    ndkVersion = "27.3.13750724"

    defaultConfig {
        applicationId = "com.sout.app"
        minSdk = 30
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
        // Native capture ships for ARM phones only; that is the
        // target hardware, and every extra ABI is dead APK weight.
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a")
        }
        // Link the C++ runtime statically: capture.cpp uses
        // std::thread and std::string, which the default system
        // STL lacks. Static keeps the APK free of an extra
        // shared library. Gradle only accepts CMake arguments
        // here, under defaultConfig.
        externalNativeBuild {
            cmake {
                arguments += "-DANDROID_STL=c++_static"
            }
        }
    }

    // AAudio capture module. CMake and the NDK come from the Android
    // SDK; CI needs an NDK installed for this to build.
    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            // Pin the CMake the CI runners preinstall.
            version = "3.31.5"
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}
