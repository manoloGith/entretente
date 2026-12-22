plugins { id("com.android.application") }

android {
    namespace = "es.viarktv"
    compileSdk = 35
    defaultConfig {
        applicationId = "es.viarktv"
        minSdk = 26
        targetSdk = 34
        versionCode = (System.getenv("GITHUB_RUN_NUMBER") ?: "1").toInt()
        versionName = "0.1.0"
    }
    signingConfigs {
        create("propia") {
            storeFile = file(System.getenv("VIARK_KEYSTORE") ?: "firma.keystore")
            storePassword = System.getenv("VIARK_KEYSTORE_CLAVE") ?: "android"
            keyAlias = System.getenv("VIARK_KEYSTORE_ALIAS") ?: "viark"
            keyPassword = System.getenv("VIARK_KEYSTORE_CLAVE") ?: "android"
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("propia")
        }
    }
    lint { checkReleaseBuilds = false }
}
