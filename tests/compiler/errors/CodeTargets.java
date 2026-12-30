@interface Declaration {}

class CodeTargets {
  Object array = new @Declaration int[1];
  Object anonymous = new @Declaration Object() {};

  <T> void use() {}

  void run() {
    this.<@Declaration String>use();
  }
}
