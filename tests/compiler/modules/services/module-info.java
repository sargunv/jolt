module tasks1.impl2 {
  requires transitive java.base;
  requires jdk.incubator.vector;
  provides demo.Task with demo.Task.First, demo.Task.Second;
  opens demo to unknown.target;
}
