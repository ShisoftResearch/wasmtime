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

rootProject.name = "transaction-kotlin"
include(":sdk")
include(":bank")
include(":collections")
include(":initialization-test")
include(":reopen-test")
include(":concurrency-test")
