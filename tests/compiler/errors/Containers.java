import java.lang.annotation.*;

@Repeatable(Events.class)
@Retention(RetentionPolicy.RUNTIME)
@interface Event {}
@interface Events { Event[] value(); }

@Repeatable(Notes.class)
@Documented
@interface Note {}
@interface Notes { Note[] value(); }

@Repeatable(Policies.class)
@Inherited
@interface Policy {}
@interface Policies { Policy[] value(); }

@Repeatable(Ops.class)
@Target(ElementType.METHOD)
@interface Op {}
@interface Ops { Op[] value(); }

@Repeatable(Uses.class)
@Target(ElementType.TYPE_USE)
@interface Use {}
@Target({ElementType.ANNOTATION_TYPE, ElementType.TYPE, ElementType.TYPE_PARAMETER})
@interface Uses { Use[] value(); }

@Repeatable(Labels.class)
@interface Label {}
@interface Labels {
    Label[] value();
    String description();
    int priority();
}
