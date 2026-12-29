@Mark
record Header<T extends Bound>(int n) implements Contract {
  @interface Mark {}

  interface Bound {}

  interface Contract {}
}
