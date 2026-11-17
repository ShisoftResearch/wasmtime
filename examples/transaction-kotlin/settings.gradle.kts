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
project(":sdk").projectDir = file("../../tools/transactional-kotlin/kotlin/sdk")
include(":bank")
include(":collections")
include(":initialization-test")
include(":reopen-test")
include(":concurrency-test")
include(":accounts")
include(":kv")
