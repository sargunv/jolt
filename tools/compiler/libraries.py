"""Pinned production sources and binary inputs. No build scripts or resolution."""

import hashlib
import os
import shutil
import tempfile
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path

CACHE = Path(__file__).resolve().parents[2] / "target/compiler-oracle/library"


def pinned(url, sha256):
    """Verify cached inputs too. Publish only a complete, verified download."""
    path = CACHE / url.rsplit("/", 1)[1]
    if path.exists():
        with path.open("rb") as file:
            if hashlib.file_digest(file, "sha256").hexdigest() != sha256:
                raise ValueError(f"wrong SHA-256 for {url}, check {path}")
        return path
    CACHE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=CACHE) as temp:
        pending = Path(temp) / path.name
        with (
            urllib.request.urlopen(url, timeout=30) as response,
            pending.open("w+b") as file,
        ):
            shutil.copyfileobj(response, file)
            file.seek(0)
            if hashlib.file_digest(file, "sha256").hexdigest() != sha256:
                raise ValueError(f"wrong SHA-256 for {url}")
        pending.replace(path)
    return path


@dataclass(frozen=True)
class Jar:
    coordinate: str
    sha256: str

    def fetch(self, classifier=""):
        group, name, version = self.coordinate.split(":")
        return pinned(
            f"https://repo.maven.apache.org/maven2/{group.replace('.', '/')}/"
            f"{name}/{version}/{name}-{version}{classifier}.jar",
            self.sha256,
        )


@dataclass(frozen=True)
class Library(Jar):
    dependencies: tuple[Jar, ...] = ()

    def sources(self):
        sources = {}
        with zipfile.ZipFile(self.fetch("-sources")) as jar:
            for entry in jar.infolist():
                name = entry.filename
                if not name.endswith(".java"):
                    continue
                if (
                    name in sources
                    or "\\" in name
                    or ":" in name
                    or any(part in ("", ".", "..") for part in name.split("/"))
                ):
                    raise ValueError(
                        f"invalid source path in {self.coordinate}: {name}"
                    )
                sources[name] = jar.read(entry).decode()
        if not sources:
            raise ValueError(f"no Java sources in {self.coordinate}")
        return sources


@dataclass(frozen=True)
class JdkModule:
    """Compile a JDK module directly from the pinned $JAVA_HOME/lib/src.zip."""

    module: str
    dependencies: tuple[Jar, ...] = ()

    def sources(self):
        prefix = f"{self.module}/"
        sources = {}
        with zipfile.ZipFile(
            Path(os.environ["JAVA_HOME"]) / "lib/src.zip"
        ) as jar:
            for entry in jar.infolist():
                name = entry.filename
                if not name.startswith(prefix) or not name.endswith(".java"):
                    continue
                sources[name.removeprefix(prefix)] = jar.read(entry).decode()
        if not sources:
            raise ValueError(f"no Java sources for JDK module {self.module}")
        return sources


SLF4J_API = Jar(
    "org.slf4j:slf4j-api:2.0.17",
    "7b751d952061954d5abfed7181c1f645d336091b679891591d63329c622eb832",
)

JACKSON_ANNOTATIONS = Jar(
    "com.fasterxml.jackson.core:jackson-annotations:2.18.3",
    "8aa5740d80b5a5025508b41bbadbaa1fb3772267c628b2e30681a4f45f8b8931",
)
JACKSON_CORE = Jar(
    "com.fasterxml.jackson.core:jackson-core:2.18.3",
    "056bc4d3e5e53ce821450fa97b3f9e0f8dde125cf6da6884353bb1f09582e1d9",
)
JACKSON_DATABIND = Jar(
    "com.fasterxml.jackson.core:jackson-databind:2.18.3",
    "510bdda75a7a6186c5bf33b851239488a1450906ae5757121f2e1cc48a7e108f",
)
JACKSON_DEPS = (JACKSON_CORE, JACKSON_ANNOTATIONS, JACKSON_DATABIND)

JSPECIFY = Jar(
    "org.jspecify:jspecify:1.0.0",
    "1fad6e6be7557781e4d33729d49ae1cdc8fdda6fe477bb0cc68ce351eafdfbab",
)

# Spring compiles its Kotlin integration from Java sources.
# The Spring Framework v7.0.8 build pins Kotlin in gradle.properties.
SPRING_CORE = Jar(
    "org.springframework:spring-core:7.0.8",
    "726ba2a5130833644bdf267a55ff26e1f52e8dcc9aa1ffa06904ca9c14619f25",
)
COMMONS_LOGGING = Jar(
    "commons-logging:commons-logging:1.3.5",
    "6d7a744e4027649fbb50895df9497d109f98c766a637062fe8d2eabbb3140ba4",
)
KOTLIN_REFLECT = Jar(
    "org.jetbrains.kotlin:kotlin-reflect:2.2.21",
    "44380abf37d245ce5c0f294f43512d1c39a59642bfa463922c74e96877cf49f8",
)
KOTLIN_STDLIB = Jar(
    "org.jetbrains.kotlin:kotlin-stdlib:2.2.21",
    "6558a3d233da56a20934b32159f9db5f86ed5816ef098f78a2c223dc6abb79dd",
)
SPRING_DEPS = (
    SPRING_CORE,
    COMMONS_LOGGING,
    JSPECIFY,
    KOTLIN_REFLECT,
    KOTLIN_STDLIB,
)
SPRING_AOP = Jar(
    "org.springframework:spring-aop:7.0.8",
    "1178f039e087884174e2affc46e484f4a8bd7f2a4e011d33dd9137709f740f80",
)
SPRING_BEANS = Jar(
    "org.springframework:spring-beans:7.0.8",
    "6ec2e361a8872a71d8b1ff66f1bcb8cfa29fcc437931998919da7cecfb59b45b",
)
SPRING_EXPRESSION = Jar(
    "org.springframework:spring-expression:7.0.8",
    "3c97c38ab59c77ee886e08ccf8096f6bb58a1245f68dfed7a40e93f41c435f9a",
)
SPRING_INSTRUMENT = Jar(
    "org.springframework:spring-instrument:7.0.8",
    "8bfaa52b43a144407735390b45856add034b42059de35b7275a9de872b3b8891",
)
REACTIVE_STREAMS = Jar(
    "org.reactivestreams:reactive-streams:1.0.4",
    "f75ca597789b3dac58f61857b9ac2e1034a68fa672db35055a8fb4509e325f28",
)
REACTOR_CORE = Jar(
    "io.projectreactor:reactor-core:3.8.6",
    "ffc646b225465efce55d3ea350f1bcd1d27d4a56e912323e316dd8e6d04bff11",
)
JAKARTA_INJECT = Jar(
    "jakarta.inject:jakarta.inject-api:2.0.1",
    "f7dc98062fccf14126abb751b64fab12c312566e8cbdc8483598bffcea93af7c",
)
GROOVY = Jar(
    "org.apache.groovy:groovy:5.0.6",
    "32338cdd9f6d842a534ea086242bf874385ee5be6973dc3de72f7605bf600394",
)
ASPECTJ_WEAVER = Jar(
    "org.aspectj:aspectjweaver:1.9.25",
    "a7ec6d1f7dd819d743e3a20f95609ec91e41f0b7b4e542b2ff62cfa0eb69b67e",
)
KOTLIN_COROUTINES = Jar(
    "org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.10.2",
    "5ca175b38df331fd64155b35cd8cae1251fa9ee369709b36d42e0a288ccce3fd",
)

# Keep the three external classpaths independent of the Spring modules
# under test so a combined build can supply all of them as source.
SPRING_BEANS_DEPS = (
    *SPRING_DEPS,
    JAKARTA_INJECT,
    GROOVY,
    Jar(
        "org.apache.groovy:groovy-xml:5.0.6",
        "dbac2f3fa91b6671dda3e01ae8612168ef6c5c65e5670c9f8b95e953f393e5c2",
    ),
    REACTIVE_STREAMS,
    Jar(
        "org.yaml:snakeyaml:2.6",
        "c8f7a98e7394adda02f6317249710e4d1b4c7a25aa8c7eace0c2eea52eb8bf85",
    ),
)
SPRING_AOP_DEPS = (
    *SPRING_DEPS,
    REACTIVE_STREAMS,
    Jar(
        "org.apache.commons:commons-pool2:2.12.1",
        "5273c8bc8c0dca2211175c0d27efbd7228efae99689aac001a8e1ef8e872e9ef",
    ),
    ASPECTJ_WEAVER,
    KOTLIN_COROUTINES,
    Jar(
        "org.jetbrains.kotlinx:kotlinx-coroutines-reactive:1.10.2",
        "12a7bd4fb4e6a1a5a55f9a32ce4beffda543036cf14fd10a077285381a9dfafe",
    ),
    Jar(
        "org.jetbrains.kotlinx:kotlinx-coroutines-reactor:1.10.2",
        "3a873628e7744f3fb8a3145bb086530e43d1a35c568265d12650c7219b80a0da",
    ),
    REACTOR_CORE,
)
SPRING_CONTEXT_DEPS = (
    *SPRING_DEPS,
    Jar(
        "io.micrometer:micrometer-observation:1.16.6",
        "4c0826d5e7c8522a8e111470b4e77f77b0a10f520eb5502ddd143fdbcedb2340",
    ),
    Jar(
        "io.micrometer:micrometer-commons:1.16.6",
        "45aff76226830db257f4bc39a5bcff83d633e572fee9dc4e45cfa12af9a0a49a",
    ),
    Jar(
        "io.micrometer:context-propagation:1.2.1",
        "5b69e2100640879ccf4b20673ced86de560b8e217b55542f85a53d3563b72aaa",
    ),
    REACTIVE_STREAMS,
    REACTOR_CORE,
    Jar(
        "jakarta.annotation:jakarta.annotation-api:3.0.0",
        "b01f55552284cfb149411e64eabca75e942d26d2e1786b32914250e4330afaa2",
    ),
    Jar(
        "jakarta.ejb:jakarta.ejb-api:4.0.1",
        "46ca52e9a1df47012ebcccb5319b5709f5b0c7214f954f3337e6edd2dfe6cb15",
    ),
    Jar(
        "jakarta.enterprise.concurrent:jakarta.enterprise.concurrent-api:3.1.1",
        "4e96fe31b9e64d8a9a8ddc68189e7f2bc39aa50feea4c65665a26662f9e8bd98",
    ),
    JAKARTA_INJECT,
    Jar(
        "jakarta.validation:jakarta.validation-api:3.1.0",
        "1a18593d8ba9b48215ca4993e51a4451c804a82f89e8d0d4a31a5e6b8731d4a7",
    ),
    Jar(
        "javax.money:money-api:1.1",
        "3eda6a1379b57bdcd92f1edd39a47b945fea481cb38744335bee2adf218e4b17",
    ),
    GROOVY,
    Jar(
        "org.apache-extras.beanshell:bsh:2.0b6",
        "a17955976070c0573235ee662f2794a78082758b61accffce8d3f8aedcd91047",
    ),
    ASPECTJ_WEAVER,
    Jar(
        "org.crac:crac:1.4.0",
        "571d5b655c5a5a65129473d6d5a02ba101ec483665c7ac4a68a3f6a8c3d3564c",
    ),
    Jar(
        "org.hibernate.validator:hibernate-validator:9.1.0.Final",
        "4dea20c780d12e8ad6e1fe7d695460af74f8668df9eb58910991919194412188",
    ),
    KOTLIN_COROUTINES,
)

# Library hashes cover the sources JAR. Jar hashes cover the binary JARs
# in class or module path order, including required transitive dependencies.
LIBRARIES = {
    "guava": Library(
        "com.google.guava:guava:33.4.8-jre",
        "9d3c6aad893daac9d4812eb9fa4c3f7956a9f2e472eb7df2fea0e467fed7e766",
        (
            # The POM also lists listenablefuture:9999, an empty placeholder.
            Jar(
                "com.google.guava:failureaccess:1.0.3",
                "cbfc3906b19b8f55dd7cfd6dfe0aa4532e834250d7f080bd8d211a3e246b59cb",
            ),
            JSPECIFY,
            Jar(
                "com.google.errorprone:error_prone_annotations:2.36.0",
                "77440e270b0bc9a249903c5a076c36a722c4886ca4f42675f2903a1c53ed61a5",
            ),
            Jar(
                "com.google.j2objc:j2objc-annotations:3.0.0",
                "88241573467ddca44ffd4d74aa04c2bbfd11bf7c17e0c342c94c9de7a70a7c64",
            ),
        ),
    ),
    "spring-expression": Library(
        SPRING_EXPRESSION.coordinate,
        "35517249c504d1d4550186808665587c8bb5be953cb6cbbb3856804194e790e9",
        SPRING_DEPS,
    ),
    "spring-beans": Library(
        SPRING_BEANS.coordinate,
        "d75bdcfe142b1576f72356748292cad5c21872a52be2c7f2920a9795bb3c52a5",
        SPRING_BEANS_DEPS,
    ),
    "spring-aop": Library(
        SPRING_AOP.coordinate,
        "580610d9e5e2418ea48f64850673ed1d1fdc2d9c8e5cf6e9cfaece1e61b70522",
        (SPRING_BEANS, *SPRING_AOP_DEPS),
    ),
    "spring-context": Library(
        "org.springframework:spring-context:7.0.8",
        "a28b30679b51bcf8aac7f06cb564a379cc2d6c4891b2e2dfc738ddd750c6278e",
        (
            SPRING_AOP,
            SPRING_BEANS,
            SPRING_EXPRESSION,
            SPRING_INSTRUMENT,
            *SPRING_CONTEXT_DEPS,
        ),
    ),
    "spring-instrument": Library(
        SPRING_INSTRUMENT.coordinate,
        "4e01db370cf77f9abaff27e914bcd44ac6bbb1b983e392d7bb5877c49cd7547d",
    ),
    "spring-context-indexer": Library(
        "org.springframework:spring-context-indexer:7.0.8",
        "58a0b777a75bc655d130e8c2942f8a28b2c6798b58a12f53b86c18ae09fc514d",
    ),
    "antlr": Library(
        "org.antlr:antlr4-runtime:4.13.2",
        "4100b1df2f38152d8502e89195b94654d9aa22f5b6c47aca7b6a7f3194b5fbb0",
    ),
    "snakeyaml": Library(
        "org.yaml:snakeyaml:2.4",
        "0a3c537e86cbb13a9a31ab138c13cee0b2c2cedc17dba38e0dc1f24a2053d8af",
    ),
    "gson": Library(
        "com.google.code.gson:gson:2.10.1",
        "eee1cc5c1f4267ee194cc245777e68084738ef390acd763354ce0ff6bfb7bcc1",
    ),
    "javapoet": Library(
        "com.squareup:javapoet:1.13.0",
        "d1699067787846453fdcc104aeba3946f070fb2c167cfb3445838e4c86bb1f11",
    ),
    "jackson-annotations": Library(
        JACKSON_ANNOTATIONS.coordinate,
        "af8d284623e54c317ec2209b3c6640f956080a46da5fb4a3001a0c9b645e53f6",
    ),
    "jackson-core": Library(
        JACKSON_CORE.coordinate,
        "10f173582248ac18958cc45adf9a4a6ebeecfdd54df4cda604ede609d0b6540a",
        # Jackson shades this dependency after compiling its sources.
        (
            Jar(
                "ch.randelshofer:fastdoubleparser:1.0.90",
                "e06f1063e1df20b187ef5d06c56c0a3feed079dfaf85a01a6948f3dcb602472f",
            ),
        ),
    ),
    "jackson-databind": Library(
        JACKSON_DATABIND.coordinate,
        "c2906e8d0c3ff5c35658e3627f06870377e744243565198aaad00a90e5dc1d46",
        (JACKSON_ANNOTATIONS, JACKSON_CORE),
    ),
    "jackson-dataformat-cbor": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-cbor:2.18.3",
        "2f3ad18835884789c39fca805d8a3abc9323e8c6ec08abaef940670f0edf8ca2",
        JACKSON_DEPS,
    ),
    "jackson-dataformat-csv": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-csv:2.18.3",
        "3f29628e2789a60b97df8abadacd3a79cabd236a2d9d9a78643b138ee47be1a9",
        JACKSON_DEPS,
    ),
    "jackson-dataformat-properties": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-properties:2.18.3",
        "4f8190debe9d9772695ccebbaee3a401083fbeef88b65aaae87800caf9e7a7ff",
        JACKSON_DEPS,
    ),
    "jackson-dataformat-smile": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-smile:2.18.3",
        "dd093e63af43e818808219dd937d8451baa1918480efcef9620969e3a1c8213e",
        JACKSON_DEPS,
    ),
    "jackson-dataformat-xml": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-xml:2.18.3",
        "ed3bc424469cea5780bcbd0184a01557fd15c91d10c69cd2075bb59498c184a8",
        (
            *JACKSON_DEPS,
            Jar(
                "org.codehaus.woodstox:stax2-api:4.2.2",
                "a61c48d553efad78bc01fffc4ac528bebbae64cbaec170b2a5e39cf61eb51abe",
            ),
            Jar(
                "com.fasterxml.woodstox:woodstox-core:7.0.0",
                "eeb3853282c24964a93a6eb4c1bbcb60c8d09fd8e0ffc75ab64ad21045a1fa78",
            ),
        ),
    ),
    "jackson-dataformat-yaml": Library(
        "com.fasterxml.jackson.dataformat:jackson-dataformat-yaml:2.18.3",
        "d0cc17d710f15b908940bfaf37290ddcf0f6d15c27a57c53136743687fad228b",
        (
            *JACKSON_DEPS,
            Jar(
                "org.yaml:snakeyaml:2.3",
                "63a76fe66b652360bd4c2c107e6f0258daa7d4bb492008ba8c26fcd230ff9146",
            ),
        ),
    ),
    "jackson-datatype-jdk8": Library(
        "com.fasterxml.jackson.datatype:jackson-datatype-jdk8:2.18.3",
        "c3a2cc2adb931186811adf956b819068bcbefa392c1217468b0dc9adae4cfeb3",
        JACKSON_DEPS,
    ),
    "jackson-datatype-jsr310": Library(
        "com.fasterxml.jackson.datatype:jackson-datatype-jsr310:2.18.3",
        "b0804c86a62b2a3cfdcaa9b40eade3b03f64fcc53ad873f3cbfcfa8e0adc9570",
        JACKSON_DEPS,
    ),
    "jackson-datatype-jsr353": Library(
        "com.fasterxml.jackson.datatype:jackson-datatype-jsr353:2.18.3",
        "aa3abbbc3364db75287ebd1961371488062f11ee480c226ceb85805b987824da",
        (
            *JACKSON_DEPS,
            # GlassFish provides the JSON-P API and its runtime in one JAR.
            Jar(
                "org.glassfish:javax.json:1.1.4",
                "17fdeb7e22375a7fb40bb0551306f6dcf2b5743078668adcdf6c642c9a9ec955",
            ),
        ),
    ),
    "jackson-module-parameter-names": Library(
        "com.fasterxml.jackson.module:jackson-module-parameter-names:2.18.3",
        "2d4730860882753faa87940bf2e2df9bdb7de616156fd0f0ab6dffeeb2b4637a",
        JACKSON_DEPS,
    ),
    "jopt-simple": Library(
        "net.sf.jopt-simple:jopt-simple:5.0.4",
        "06b283801a5a94ef697b7f2c79a048c4e2f848b3daddda61cab74d882bdd97a5",
    ),
    "lz4-java": Library(
        "org.lz4:lz4-java:1.8.0",
        "53ac09a2d80ba5d0b7078f9cbc572dd4a5377a37d08b3333dd4b2ffe2143650f",
    ),
    "checker-qual": Library(
        "org.checkerframework:checker-qual:3.49.2",
        "4eb3d30ab38fda99c5c9fbd3ae0c97eff2e71195e2726a01c115d9ed661fbdd6",
    ),
    "commons-codec": Library(
        "commons-codec:commons-codec:1.18.0",
        "6c50e3dd81284139baddf94b3d0f78d25135eea0853f6495267196cdcf5949e3",
    ),
    "commons-cli": Library(
        "commons-cli:commons-cli:1.9.0",
        "d551046d6abf01a6cd27cacb607b320daa90ade1b7a6e96ea98d142b18d9170e",
    ),
    "commons-lang3": Library(
        "org.apache.commons:commons-lang3:3.17.0",
        "5fdcac21ad329766054a95367d7583dfcdca737d221d5e01a5f2a198c04c6b18",
    ),
    "re2j": Library(
        "com.google.re2j:re2j:1.8",
        "4378db846db2d91c8028fe32efcb183a1f1b4157339d0a3b4c46b2c6b0655d7c",
    ),
    "json": Library(
        "org.json:json:20250517",
        "e946f18024a64653f6514d8706201b479c908bb2ace04eeab0fe3145721514a4",
    ),
    "minimal-json": Library(
        "com.eclipsesource.minimal-json:minimal-json:0.9.5",
        "1c61bbfa809570805843aef0a91280698172ab6bd91126e76a68cf099aebdd70",
    ),
    "murmur": Library(
        "com.sangupta:murmur:1.0.0",
        "09dac3f5b2bdea65f8e515ddaa7047768e1a6b499bed4e12b50d9adc1b14c86d",
    ),
    "commons-csv": Library(
        "org.apache.commons:commons-csv:1.9.0",
        "c37c1f3c1fa7ce5cff271d599533952d26230cec8297011c9ee7a24d3c6c99cc",
    ),
    "slf4j": Library(
        SLF4J_API.coordinate,
        "db0d08d8efa05ad19d174d747bd9d8e68dbb02b596812fe7b3a681656e346694",
    ),
    "slf4j-simple": Library(
        "org.slf4j:slf4j-simple:2.0.17",
        "30b660e79419bfcebd678e75bdfe3644eaf325f50253a68395d93634da5953df",
        (SLF4J_API,),
    ),
    "slf4j-jdk14": Library(
        "org.slf4j:slf4j-jdk14:2.0.17",
        "6d2fc49bf67e5f52ba91e69b78acdb35144cfd3d22d027e1f246da70c613e444",
        (SLF4J_API,),
    ),
    "slf4j-nop": Library(
        "org.slf4j:slf4j-nop:2.0.17",
        "8a7beeaa6ab09b8f90ca8658eb3a0a14188bd6fe9dc827dcfc56acc95c9ceab8",
        (SLF4J_API,),
    ),
    "slf4j-ext": Library(
        "org.slf4j:slf4j-ext:2.0.17",
        "828b2e58bf64bcaae4ee98c84372a27e1307b35e0903a972b266f33c551d2479",
        (
            SLF4J_API,
            Jar(
                "ch.qos.cal10n:cal10n-api:0.8.1",
                "b7a110770766cd2742eba4ee894713b17e69262841f8aeea8b3d1a666fb7d260",
            ),
            Jar(
                "javassist:javassist:3.4.GA",
                "72a8037f9e427cdbe3b31811cda5f39ddbd885333d3be09376e68c4fcf25b434",
            ),
        ),
    ),
    "slf4j-reload4j": Library(
        "org.slf4j:slf4j-reload4j:2.0.17",
        "58faf8a8a2892fae5b699277c20c38291da093444a0618b2ba08aca016e6d6c5",
        (
            SLF4J_API,
            Jar(
                "ch.qos.reload4j:reload4j:1.2.22",
                "222f90d3e69541218ef6e70547749d693bd4c1846817e5bd7949b3e28950f99f",
            ),
        ),
    ),
    "jcl-over-slf4j": Library(
        "org.slf4j:jcl-over-slf4j:2.0.17",
        "197984bfbccbf5c9201b8152c98d0d8f77253fb4ef1c59a57cf3e28d5ecf119c",
        (SLF4J_API,),
    ),
    "jul-to-slf4j": Library(
        "org.slf4j:jul-to-slf4j:2.0.17",
        "63962cb695376c541835ce130a9a734516c61628aafdb088db0241f0c9559ab2",
        (SLF4J_API,),
    ),
    "log4j-over-slf4j": Library(
        "org.slf4j:log4j-over-slf4j:2.0.17",
        "8979d8b96daf80abc693dd367747889f44903b74d2192976591cabc60f5f55fa",
        (SLF4J_API,),
    ),
    "jdk-compiler": JdkModule("jdk.compiler"),
    "lucene-core": Library(
        "org.apache.lucene:lucene-core:10.6.1",
        "806e2a9674ee407007aeac28f207211785e9e0a983557c2e2a6cabae7f481253",
    ),
    "caffeine": Library(
        "com.github.ben-manes.caffeine:caffeine:3.3.1",
        "b1c9e864d31e0faf8fdc9a7b846a4c931969fd7dec64d141286e5ee84ff514b1",
        (
            JSPECIFY,
            Jar(
                "com.google.errorprone:error_prone_annotations:2.38.0",
                "6661d5335090a5fc61dd869d2095bc6c1e2156e3aa47a6e4ababdf64c99a7889",
            ),
        ),
    ),
    "rxjava": Library(
        "io.reactivex.rxjava3:rxjava:3.1.10",
        "d549ba266ae0bd0afcdc35ccfee7e73593b7ec358e2657c5e818643a1cdff997",
        (REACTIVE_STREAMS,),
    ),
    "assertj-core": Library(
        "org.assertj:assertj-core:3.27.7",
        "5ba6de05730cf76021001f8437f35db4cb5b513465d4ace8c3a6fcd68d9a19ee",
        (
            Jar(
                "net.bytebuddy:byte-buddy:1.17.7",
                "3575dcb8a98faf943d3c1595c47a16047c4fce8a83ebbb26262f1a2f67546357",
            ),
            Jar(
                "org.opentest4j:opentest4j:1.3.0",
                "48e2df636cab6563ced64dcdff8abb2355627cb236ef0bf37598682ddf742f1b",
            ),
            Jar(
                "org.junit.jupiter:junit-jupiter-api:6.1.3",
                "555d6cf20fa1710884dd01b86cc5785397ba73e21ada2d4b784f5f1a14dcafc4",
            ),
            Jar(
                "org.junit.platform:junit-platform-commons:6.1.3",
                "a4774ae923c109544034aeae7c762cf017fbcdd1342403ba90e0921984b608c3",
            ),
            Jar(
                "org.apiguardian:apiguardian-api:1.1.2",
                "b509448ac506d607319f182537f0b35d71007582ec741832a1f111e5b5b70b38",
            ),
            Jar(
                "junit:junit:4.13.2",
                "8e495b634469d64fb8acfa3495a065cbacc8a0fff55ce1e31007be4c16dc57d3",
            ),
            Jar(
                "org.hamcrest:hamcrest:3.0",
                "5d66b6a4a680755cb6ed7cb104fa7835ef644667586ff0737adeb977c39ecdbc",
            ),
        ),
    ),
    "junit-jupiter-api": Library(
        "org.junit.jupiter:junit-jupiter-api:6.1.3",
        "ab473ece6cb3a3c6f88a22e3c87a51899118a702a2fcbaf831d63bd2df5d11e0",
        (
            Jar(
                "org.apiguardian:apiguardian-api:1.1.2",
                "b509448ac506d607319f182537f0b35d71007582ec741832a1f111e5b5b70b38",
            ),
            JSPECIFY,
            Jar(
                "org.junit.platform:junit-platform-commons:6.1.3",
                "a4774ae923c109544034aeae7c762cf017fbcdd1342403ba90e0921984b608c3",
            ),
            Jar(
                "org.opentest4j:opentest4j:1.3.0",
                "48e2df636cab6563ced64dcdff8abb2355627cb236ef0bf37598682ddf742f1b",
            ),
            KOTLIN_STDLIB,
        ),
    ),
}


@dataclass(frozen=True)
class SourceBatch:
    """Compile related artifacts together, replacing binary edges with source."""

    members: tuple[Library, ...]

    @property
    def dependencies(self):
        built = {member.coordinate for member in self.members}
        return tuple(
            dict.fromkeys(
                jar
                for member in self.members
                for jar in member.dependencies
                if jar.coordinate not in built
            )
        )

    def sources(self):
        sources = {}
        for member in self.members:
            files = member.sources()
            if overlap := sources.keys() & files.keys():
                raise ValueError(
                    f"duplicate source files in batch: {sorted(overlap)}"
                )
            sources.update(files)
        return sources


LIBRARIES["spring-combined"] = SourceBatch(
    tuple(
        LIBRARIES[name]
        for name in (
            "spring-context",
            "spring-beans",
            "spring-expression",
            "spring-aop",
            "spring-instrument",
            "spring-context-indexer",
        )
    )
)
