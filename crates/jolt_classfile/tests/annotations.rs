//! JVMS §4.7.16.1 `element_value` tag and length constraints.
use jolt_classfile::{Annotation, Annotations, Class, Constant, ElementValue, access};

fn encode(value: ElementValue) -> Result<Vec<u8>, jolt_classfile::Error> {
    let mut class = Class::new(access::PUBLIC | access::SUPER, "Sample", "java/lang/Object");
    class.annotations(&Annotations {
        visible: vec![Annotation {
            descriptor: "LAnn;".into(),
            elements: vec![("value".into(), value)],
        }],
        ..Annotations::default()
    });
    class.finish()
}

#[test]
fn annotation_array_size_is_unsigned_short() {
    let element = ElementValue::Constant(b'I', Constant::Int(0));
    assert!(encode(ElementValue::Array(vec![element.clone(); 65535])).is_ok());
    assert!(encode(ElementValue::Array(vec![element; 65536])).is_err());
}

#[test]
fn annotation_tag_requires_a_compatible_pool_entry() {
    assert!(encode(ElementValue::Constant(b'J', Constant::Float(0.0))).is_err());
    assert!(encode(ElementValue::Constant(b's', Constant::Int(1))).is_err());
}
