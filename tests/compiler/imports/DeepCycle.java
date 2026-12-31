class Grand { static class Node { interface Leaf {} } }
class East extends Grand implements West.Node.Leaf {}
class West extends Grand implements East.Node.Leaf {}

class LeftBase { interface Node {} }
class RightBase { interface Leaf { interface Child {} } }
class Left extends LeftBase implements Right.Leaf {}
class Right extends RightBase implements Left.Node, Left.Child {}
