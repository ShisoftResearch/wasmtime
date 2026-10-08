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
