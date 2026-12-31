import java.lang.annotation.*;

@Repeatable(Group.class)
@Target({ElementType.FIELD, ElementType.METHOD, ElementType.TYPE_USE})
@interface Mark {}

@Target(ElementType.FIELD)
@interface Group {
  Mark[] value();
}

@Mark @Mark
class RepeatTargets<@Mark @Mark T> {
  @Mark @Mark String field;
  @Mark @Mark void method() {}
  void receive(@Mark @Mark int n) {}
  java.util.List<@Mark @Mark String> list;
}
