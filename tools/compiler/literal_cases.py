"""Java 25 lexical translation, literal values and range diagnostics."""

from cases import invalid, program


def literal_cases():
    yield program(
        "literal-unicode",
        r"""
        System.out.println(\u0022Hello\u0022);
        System.out.println("\uD834\uDD1E\0\\u0061\u005cn");
        System.out.println((int) '\ud800');
        System.out.println((int) "\udc00".charAt(0));
        System.out.println((int) '\377');
        System.out.println("\400\378\77\01\7\s!");
        System.out.println(tr\uuuu0075e);
        System.out.println(4\u0032);
        System.out.println((int) HIGH.charAt(0) + (int) LOW.charAt(0));
        """,
        r"""
        public static final String HIGH = "\ud800";
        public static final String LOW = "\udc00";
        public static final String QUESTION = "?";
        """,
    )
    yield program(
        "literal-identifiers",
        r"""
        \u0069nt v\u200balue = 39;
        S\u0079stem.out.print\u006cn(value \u002b 3);
        """,
    )
    yield program(
        "literal-text-block",
        r'''
        String s = """
              alpha\s
                beta\
              gamma
            \t\141
            """;
        System.out.print(s);
        System.out.println("""
            a\u000d\u000a              b\u000d              c""");
        System.out.println("""
            \"""quoted\"""\s""");
        ''',
    )
    yield program(
        "literal-integer",
        """
        System.out.println(-2_147_483_648);
        System.out.println(-9_223_372_036_854_775_808L);
        System.out.println(0xffff_ffff);
        System.out.println(0x8000_0000_0000_0000L);
        System.out.println(0377_7777_7777);
        System.out.println(0B101__010L);
        """,
    )
    # Compare the actual IEEE bits. The first two numbers differ only in a
    # digit below double precision but round to different float values.
    yield program(
        "literal-hex-rounding",
        """
        System.out.println(Float.floatToRawIntBits(0x1.000001p0f));
        System.out.println(Float.floatToRawIntBits(0x1.0000010000000001p0f));
        System.out.println(Float.floatToRawIntBits(0X.8P-148F));
        System.out.println(Float.floatToRawIntBits(0x1.ffff_fep+127f));
        System.out.println(Double.doubleToRawLongBits(0x1p-1074));
        System.out.println(Double.doubleToRawLongBits(0x1.8p-1074));
        System.out.println(Double.doubleToRawLongBits(0x1.fffffffffffffp1023));
        System.out.println(Double.doubleToRawLongBits(0x0p99999999999));
        """,
    )
    for name, reason, field in (
        ("hex-tiny", "fp.number.too.small", "float f = 0x1p-150f;"),
        ("hex-huge", "fp.number.too.large", "double d = 0x1p1024;"),
        ("hex-separator", "illegal.underscore", "double d = 0x1p0_d;"),
        ("char-octal", "unclosed.char.lit", r"char c = '\400';"),
        (
            "min-long",
            "int.number.too.large",
            "long l = -(9223372036854775808L);",
        ),
    ):
        yield invalid("literal-" + name, reason, field)
