//! Java string concatenation through the standard JDK bootstrap.

use crate::{Bootstrap, Code};

impl Code {
    /// Concatenate two operands whose field descriptors are `left` and
    /// `right`. A reference requiring conversion before evaluation of the
    /// right operand must already have been converted by the caller.
    pub fn concat(&mut self, left: &str, right: &str) {
        self.invoke_dynamic(
            "makeConcat",
            &format!("({left}{right})Ljava/lang/String;"),
            Bootstrap {
                owner: "java/lang/invoke/StringConcatFactory".into(),
                name: "makeConcat".into(),
                descriptor: concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"
                )
                .into(),
                arguments: Vec::new(),
            },
        );
    }
}
