class Grand { static class Node { interface Leaf {} } }
class East extends Grand implements West.Node.Leaf {}
class West extends Grand implements East.Node.Leaf {}
