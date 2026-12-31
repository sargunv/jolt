class Root {
    interface Tag {}
}

class First extends Root implements Second.Tag {}
class Second extends Root implements First.Tag {}

class Outer implements Outer.Part {
    interface Part {}
}

class Third extends Other implements Fourth.Tag {}
class Fourth extends Other implements Third.Tag {
    interface Tag {}
}

class Other {
    interface Tag {}
}
