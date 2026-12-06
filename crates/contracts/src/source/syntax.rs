//! Validate modules before bundling and require a closed JavaScript result.
use crate::Error;
use oxc::{
    allocator::Allocator,
    ast::ast::{Argument, CallExpression, Expression, ImportExpression},
    ast_visit::{Visit, walk},
    parser::{ParseOptions, Parser},
    semantic::SemanticBuilder,
    span::SourceType,
};

/// Parse the finished output as a JavaScript script and reject unresolved runtime imports.
pub(super) fn check_script(source: &str) -> Result<(), Error> {
    if source.trim().is_empty() {
        return Err(Error(
            "Source bundler must return one non-empty JavaScript script".into(),
        ));
    }
    check_module_operations(
        "bundle.js",
        source,
        SourceType::cjs().with_script(true),
        true,
    )
}

/// Reject dynamic module names on input and all unresolved module calls on output.
pub(super) fn check_module_operations(
    file: &str,
    source: &str,
    source_type: SourceType,
    closed: bool,
) -> Result<(), Error> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type)
        .with_options(ParseOptions {
            parse_regular_expression: true,
            preserve_parens: false,
            ..ParseOptions::default()
        })
        .parse();
    let diagnostics = parsed.diagnostics;
    if !diagnostics.is_empty() {
        return Err(Error(format!("{file}: {diagnostics:?}")));
    }
    if closed {
        let diagnostics = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .build(&parsed.program)
            .diagnostics;
        if !diagnostics.is_empty() {
            return Err(Error(format!("{file}: {diagnostics:?}")));
        }
    }
    let mut modules = ModuleOperations {
        closed,
        invalid: false,
    };
    modules.visit_program(&parsed.program);
    if modules.invalid {
        let message = if closed {
            "Source bundle contains an unresolved import"
        } else {
            "dynamic module names must be resolved before publishing an orb"
        };
        return Err(Error(format!("{file}: {message}")));
    }
    Ok(())
}

struct ModuleOperations {
    closed: bool,
    invalid: bool,
}

impl<'a> Visit<'a> for ModuleOperations {
    /// Check a dynamic import before visiting imports nested in its arguments.
    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        self.invalid |= self.closed || !static_module_name(&expression.source);
        walk::walk_import_expression(self, expression);
    }

    /// Check calls to the CommonJS module loader.
    fn visit_call_expression(&mut self, expression: &CallExpression<'a>) {
        if expression.callee.is_specific_id("require") {
            self.invalid |= self.closed
                || !expression
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .is_some_and(static_module_name);
        }
        walk::walk_call_expression(self, expression);
    }
}

/// Accept a string or a template literal without substitutions as a module name.
fn static_module_name(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::StringLiteral(_) => true,
        Expression::TemplateLiteral(template) => template.expressions.is_empty(),
        _ => false,
    }
}
