import demo.Factory;

@Deprecated(since = "2")
module tasks {
  requires static transitive java.sql;
  exports demo to java.base;
  opens demo to java.sql;
  uses Runnable;
  provides Runnable with Factory;
}
