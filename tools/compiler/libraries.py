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
