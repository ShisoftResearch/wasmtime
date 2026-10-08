pluginManagement {
    repositories {
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        mavenCentral()
    }
}

rootProject.name = "deuce-kotlin-pilot"
include(":sdk", ":workloads")
include(":bounds")
include(":index")
project(":sdk").projectDir = file("../../../examples/transaction-kotlin/sdk")
