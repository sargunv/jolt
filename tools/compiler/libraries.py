"""Pinned production sources and binary inputs. No build scripts or resolution."""

import hashlib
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

# Library hashes cover the sources JAR. Jar hashes cover the binary JARs
# in classpath order, including any required transitive dependencies.
LIBRARIES = {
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
}
