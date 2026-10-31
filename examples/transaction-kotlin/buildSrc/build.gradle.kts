plugins {
    `kotlin-dsl`
}

repositories {
    mavenCentral()
    gradlePluginPortal()
}

dependencies {
    compileOnly("org.jetbrains.kotlin:kotlin-compiler-embeddable:2.4.0")
    implementation(localGroovy())
    testImplementation("org.jetbrains.kotlin:kotlin-compiler-embeddable:2.4.0")
    testImplementation("junit:junit:4.13.2")
}

kotlin.sourceSets {
    main { kotlin.srcDir("../../../tools/transactional-kotlin/kotlin/buildSrc/src/main/kotlin") }
    test { kotlin.srcDir("../../../tools/transactional-kotlin/kotlin/buildSrc/src/test/kotlin") }
}
