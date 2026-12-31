open module tasks {
  exports demo to java.sql;
  requires missing.dependency;
  exports demo to java.sql;
  opens impl to java.sql, java.sql;
  requires missing.dependency;
  opens impl to java.sql;
  requires static java.base;
  requires java.base;
  requires tasks;
}
