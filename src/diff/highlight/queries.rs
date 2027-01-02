pub const TS_HIGHLIGHTS: &str = r#"
(comment) @comment
(string) @string
(template_string) @string
(number) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
(undefined) @constant.builtin
(regex) @string.special

["const" "let" "var" "function" "class" "interface" "type" "enum" "namespace" "module" "declare" "implements" "extends" "public" "private" "protected" "readonly" "static" "abstract" "async" "await" "return" "if" "else" "for" "while" "do" "switch" "case" "default" "break" "continue" "try" "catch" "finally" "throw" "new" "delete" "typeof" "instanceof" "in" "of" "as" "is" "import" "export" "from" "default" "void"] @keyword

(type_identifier) @type
(predefined_type) @type.builtin

(function_declaration name: (identifier) @function)
(method_definition name: (property_identifier) @function.method)
(call_expression function: (identifier) @function)
(call_expression function: (member_expression property: (property_identifier) @function.method))
(arrow_function) @function

(property_identifier) @property
(shorthand_property_identifier) @property
(shorthand_property_identifier_pattern) @property

["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["." "," ";" ":"] @punctuation.delimiter
"#;

pub const TSX_HIGHLIGHTS: &str = r#"
(comment) @comment
(string) @string
(template_string) @string
(number) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
(undefined) @constant.builtin
(regex) @string.special

["const" "let" "var" "function" "class" "interface" "type" "enum" "namespace" "module" "declare" "implements" "extends" "public" "private" "protected" "readonly" "static" "abstract" "async" "await" "return" "if" "else" "for" "while" "do" "switch" "case" "default" "break" "continue" "try" "catch" "finally" "throw" "new" "delete" "typeof" "instanceof" "in" "of" "as" "is" "import" "export" "from" "default" "void"] @keyword

(type_identifier) @type
(predefined_type) @type.builtin

(function_declaration name: (identifier) @function)
(method_definition name: (property_identifier) @function.method)
(call_expression function: (identifier) @function)
(call_expression function: (member_expression property: (property_identifier) @function.method))
(arrow_function) @function

(property_identifier) @property
(shorthand_property_identifier) @property
(shorthand_property_identifier_pattern) @property

(jsx_element open_tag: (jsx_opening_element name: (identifier) @tag))
(jsx_element close_tag: (jsx_closing_element name: (identifier) @tag))
(jsx_self_closing_element name: (identifier) @tag)
(jsx_attribute (property_identifier) @attribute)

["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["." "," ";" ":"] @punctuation.delimiter
"#;

pub const JS_HIGHLIGHTS: &str = r#"
(comment) @comment
(string) @string
(template_string) @string
(number) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
(undefined) @constant.builtin
(regex) @string.special

["const" "let" "var" "function" "class" "extends" "async" "await" "return" "if" "else" "for" "while" "do" "switch" "case" "default" "break" "continue" "try" "catch" "finally" "throw" "new" "delete" "typeof" "instanceof" "in" "of" "import" "export" "from" "default" "void"] @keyword

(function_declaration name: (identifier) @function)
(method_definition name: (property_identifier) @function.method)
(call_expression function: (identifier) @function)
(call_expression function: (member_expression property: (property_identifier) @function.method))
(arrow_function) @function

(property_identifier) @property
(shorthand_property_identifier) @property

(jsx_element open_tag: (jsx_opening_element name: (identifier) @tag))
(jsx_element close_tag: (jsx_closing_element name: (identifier) @tag))
(jsx_self_closing_element name: (identifier) @tag)
(jsx_attribute (property_identifier) @attribute)

["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["." "," ";" ":"] @punctuation.delimiter
"#;

pub const RUST_HIGHLIGHTS: &str = r#"
; Comments
; Regular comments (line_comment and block_comment capture the entire comment)
(line_comment) @comment
(block_comment) @comment
; Doc comment parts need explicit captures to prevent operator conflicts
; The "/" in "///" and "!" in "//!" would otherwise match operator patterns
(outer_doc_comment_marker) @comment
(inner_doc_comment_marker) @comment
(doc_comment) @comment

; Strings and literals
(string_literal) @string
(raw_string_literal) @string
(char_literal) @string
(integer_literal) @number
(float_literal) @number
(boolean_literal) @constant.builtin

; Types
(type_identifier) @type
(primitive_type) @type.builtin

; Functions
(function_item (identifier) @function)
(function_signature_item (identifier) @function)
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function.method))
(call_expression function: (scoped_identifier name: (identifier) @function))
(generic_function function: (identifier) @function)
(generic_function function: (scoped_identifier name: (identifier) @function))

; Macros
(macro_invocation macro: (identifier) @function.macro "!" @function.macro)
(macro_definition "macro_rules!" @function.macro)

; Fields and properties
(field_identifier) @variable.member
(shorthand_field_identifier) @variable.member

; Labels and lifetimes
(lifetime (identifier) @label)

; Parameters
(parameter (identifier) @variable.parameter)

; Modules
(mod_item name: (identifier) @module)
(scoped_identifier path: (identifier) @module)

; Self, crate, and special
(self) @variable.builtin
(crate) @keyword
(super) @keyword
(mutable_specifier) @keyword

; Keywords
"as" @keyword
"async" @keyword
"await" @keyword
"break" @keyword
"const" @keyword
"continue" @keyword
"dyn" @keyword
"else" @keyword
"enum" @keyword
"extern" @keyword
"fn" @keyword
"for" @keyword
"if" @keyword
"impl" @keyword
"in" @keyword
"let" @keyword
"loop" @keyword
"match" @keyword
"mod" @keyword
"move" @keyword
"pub" @keyword
"ref" @keyword
"return" @keyword
"static" @keyword
"struct" @keyword
"trait" @keyword
"type" @keyword
"unsafe" @keyword
"use" @keyword
"where" @keyword
"while" @keyword

; Operators
; Note: "/" and "!" are not matched globally to avoid conflicts with doc comments
; They are highlighted via binary_expression and unary_expression patterns below
"*" @operator
"&" @operator
"=" @operator
"+" @operator
"-" @operator
"%" @operator
"<" @operator
">" @operator
"==" @operator
"!=" @operator
"<=" @operator
">=" @operator
"&&" @operator
"||" @operator
"+=" @operator
"-=" @operator
"*=" @operator
"/=" @operator
".." @operator
"..=" @operator
"=>" @operator
"->" @operator
"?" @operator

; Division and negation operators in specific contexts
(binary_expression "/" @operator)
(unary_expression "!" @operator)

; Punctuation
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"::" @punctuation.delimiter
":" @punctuation.delimiter
"#;

pub const RUBY_HIGHLIGHTS: &str = r#"
; Comments
(comment) @comment

; Strings and symbols
(string) @string
(bare_string) @string
(subshell) @string
(heredoc_body) @string
(heredoc_beginning) @string
(simple_symbol) @string.special
(delimited_symbol) @string.special
(hash_key_symbol) @string.special
(bare_symbol) @string.special
(regex) @string.special

; Literals
(integer) @number
(float) @number
(nil) @constant.builtin
(true) @constant.builtin
(false) @constant.builtin

; Constants
(constant) @type

; Variables
(instance_variable) @property
(class_variable) @property
(global_variable) @variable.builtin
(self) @variable.builtin
(super) @variable.builtin

; Parameters
(block_parameter (identifier) @variable.parameter)
(block_parameters (identifier) @variable.parameter)
(method_parameters (identifier) @variable.parameter)
(keyword_parameter name: (identifier) @variable.parameter)
(optional_parameter name: (identifier) @variable.parameter)
(splat_parameter (identifier) @variable.parameter)
(hash_splat_parameter (identifier) @variable.parameter)

; Functions and methods
(method name: (identifier) @function)
(method name: (constant) @function)
(singleton_method name: (identifier) @function)
(call method: (identifier) @function.method)
(call method: (constant) @function.method)

; Keywords
"alias" @keyword
"and" @keyword
"begin" @keyword
"break" @keyword
"case" @keyword
"class" @keyword
"def" @keyword
"do" @keyword
"else" @keyword
"elsif" @keyword
"end" @keyword
"ensure" @keyword
"for" @keyword
"if" @keyword
"in" @keyword
"module" @keyword
"next" @keyword
"or" @keyword
"rescue" @keyword
"retry" @keyword
"return" @keyword
"then" @keyword
"unless" @keyword
"until" @keyword
"when" @keyword
"while" @keyword
"yield" @keyword
"not" @keyword
"defined?" @keyword

; Operators
"=" @operator
"=>" @operator
"->" @operator
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"%" @operator
"**" @operator
"==" @operator
"!=" @operator
"<" @operator
">" @operator
"<=" @operator
">=" @operator
"<=>" @operator
"&&" @operator
"||" @operator
"!" @operator
"&" @operator
"|" @operator
"^" @operator
"~" @operator
"<<" @operator
">>" @operator
".." @operator
"..." @operator

; Punctuation
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"," @punctuation.delimiter
";" @punctuation.delimiter
"." @punctuation.delimiter
":" @punctuation.delimiter
"::" @punctuation.delimiter
"#;

pub const JSON_HIGHLIGHTS: &str = r#"
(string) @string
(number) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
(pair key: (string) @property)

"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
":" @punctuation.delimiter
"," @punctuation.delimiter
"#;

pub const PYTHON_HIGHLIGHTS: &str = r#"
; Comments and strings
(comment) @comment
(string) @string
(escape_sequence) @string.special

; Literals
(integer) @number
(float) @number
(none) @constant.builtin
(true) @constant.builtin
(false) @constant.builtin

; Types and attributes
(type (identifier) @type)
(attribute attribute: (identifier) @property)

; Functions
(function_definition name: (identifier) @function)
(call function: (identifier) @function)
(call function: (attribute attribute: (identifier) @function.method))
(decorator) @function
(decorator (identifier) @function)

; Keywords
"as" @keyword
"assert" @keyword
"async" @keyword
"await" @keyword
"break" @keyword
"class" @keyword
"continue" @keyword
"def" @keyword
"del" @keyword
"elif" @keyword
"else" @keyword
"except" @keyword
"finally" @keyword
"for" @keyword
"from" @keyword
"global" @keyword
"if" @keyword
"import" @keyword
"lambda" @keyword
"nonlocal" @keyword
"pass" @keyword
"raise" @keyword
"return" @keyword
"try" @keyword
"while" @keyword
"with" @keyword
"yield" @keyword
"match" @keyword
"case" @keyword
"and" @operator
"or" @operator
"not" @operator
"in" @operator
"is" @operator

"#;

pub const GO_HIGHLIGHTS: &str = r#"
; Comments and strings
(comment) @comment
(interpreted_string_literal) @string
(raw_string_literal) @string
(rune_literal) @string

; Literals
(int_literal) @number
(float_literal) @number
(true) @constant.builtin
(false) @constant.builtin
(nil) @constant.builtin

; Types
(type_identifier) @type
(type_spec name: (type_identifier) @type)

; Functions
(function_declaration name: (identifier) @function)
(method_declaration name: (field_identifier) @function.method)
(call_expression function: (identifier) @function)
(call_expression function: (selector_expression field: (field_identifier) @function.method))

; Fields
(field_identifier) @property

; Package
(package_identifier) @module

; Keywords
"break" @keyword
"case" @keyword
"chan" @keyword
"const" @keyword
"continue" @keyword
"default" @keyword
"defer" @keyword
"else" @keyword
"fallthrough" @keyword
"for" @keyword
"func" @keyword
"go" @keyword
"goto" @keyword
"if" @keyword
"import" @keyword
"interface" @keyword
"map" @keyword
"package" @keyword
"range" @keyword
"return" @keyword
"select" @keyword
"struct" @keyword
"switch" @keyword
"type" @keyword
"var" @keyword

; Operators
"=" @operator
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"%" @operator
"!" @operator
"<" @operator
">" @operator
"&" @operator
"|" @operator
"^" @operator
":=" @operator
"==" @operator
"!=" @operator
"<=" @operator
">=" @operator
"&&" @operator
"||" @operator
"++" @operator
"--" @operator
"+=" @operator
"-=" @operator
"<-" @operator

; Punctuation
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"." @punctuation.delimiter
"," @punctuation.delimiter
";" @punctuation.delimiter
":" @punctuation.delimiter
"#;

pub const CSS_HIGHLIGHTS: &str = r"
(comment) @comment
(string_value) @string
(integer_value) @number
(float_value) @number
(color_value) @constant
(property_name) @property
(tag_name) @tag
(class_name) @type
(id_name) @constant
(at_keyword) @keyword
";

pub const HTML_HIGHLIGHTS: &str = r"
(comment) @comment
(quoted_attribute_value) @string
(tag_name) @tag
(attribute_name) @attribute
";

pub const TOML_HIGHLIGHTS: &str = r"
(comment) @comment
(string) @string
(integer) @number
(float) @number
(boolean) @constant.builtin
(bare_key) @property
(dotted_key) @property
";

pub const BASH_HIGHLIGHTS: &str = r"
(comment) @comment
(string) @string
(raw_string) @string
(number) @number
(command_name) @function
(variable_name) @variable
";

pub const MD_HIGHLIGHTS: &str = r"
(atx_heading
  (atx_h1_marker) @markup.delimiter
  heading_content: (inline) @markup.heading.1)

(atx_heading
  (atx_h2_marker) @markup.delimiter
  heading_content: (inline) @markup.heading.2)

(atx_heading
  [
    (atx_h3_marker)
    (atx_h4_marker)
    (atx_h5_marker)
    (atx_h6_marker)
  ] @markup.delimiter
  heading_content: (inline) @markup.heading)

(setext_heading
  (paragraph) @markup.heading.1
  (setext_h1_underline) @markup.delimiter)

(setext_heading
  (paragraph) @markup.heading.2
  (setext_h2_underline) @markup.delimiter)

(thematic_break) @markup.delimiter
(fenced_code_block_delimiter) @markup.delimiter
(info_string (language) @markup.list)
(indented_code_block) @markup.code
(fenced_code_block
  (code_fence_content) @markup.code)
(fenced_code_block
  (info_string)
  (code_fence_content) @none)

(block_quote) @markup.quote
(block_quote_marker) @markup.delimiter
(block_continuation) @markup.delimiter

[
  (list_marker_plus)
  (list_marker_minus)
  (list_marker_star)
  (list_marker_dot)
  (list_marker_parenthesis)
  (task_list_marker_checked)
  (task_list_marker_unchecked)
] @markup.list

(pipe_table_header) @markup.heading
(pipe_table_delimiter_row) @markup.delimiter

(link_label) @markup.link
(link_destination) @markup.link.url
(link_title) @string
(backslash_escape) @string.special
";

pub const MD_INJECTIONS: &str = r#"
(fenced_code_block
  (info_string
    (language) @injection.language)
  (code_fence_content) @injection.content
  (#set! injection.include-children))

((html_block) @injection.content
  (#set! injection.language "html")
  (#set! injection.include-children))

((plus_metadata) @injection.content
  (#set! injection.language "toml")
  (#set! injection.include-children))

([(inline) (pipe_table_cell)] @injection.content
  (#set! injection.language "markdown_inline")
  (#set! injection.include-children))
"#;

pub const MD_INLINE_HIGHLIGHTS: &str = r#"
(strong_emphasis) @markup.strong
(emphasis) @markup.emphasis
(strikethrough) @markup.strikethrough
(code_span) @markup.code

[
  (link_text)
  (link_label)
  (image_description)
] @markup.link

[
  (link_destination)
  (uri_autolink)
  (email_autolink)
] @markup.link.url

(link_title) @string
(backslash_escape) @string.special

[
  (emphasis_delimiter)
  (code_span_delimiter)
] @markup.delimiter

(inline_link
  ["[" "]" "(" ")"] @markup.delimiter)

(image
  ["!" "[" "]" "(" ")"] @markup.delimiter)

(shortcut_link
  ["[" "]"] @markup.delimiter)
"#;

/*
Portions of `ZIG_HIGHLIGHTS` are adapted from tree-sitter-zig 1.1.2
`queries/highlights.scm` and remapped to Lumiere's supported capture names.

Upstream project: https://github.com/tree-sitter-grammars/tree-sitter-zig

MIT License

Copyright (c) 2024 Amaan Qureshi <amaanq12@gmail.com>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
pub const ZIG_HIGHLIGHTS: &str = r#"
; Variables
(identifier) @variable

; Parameters
(parameter
  name: (identifier) @variable.parameter)

((payload
  (identifier) @variable.parameter)
  (#set! "priority" 110))

; Types
(parameter
  type: (identifier) @type)

((identifier) @type
  (#match? @type "^[A-Z_][a-zA-Z0-9_]*$"))

(variable_declaration
  (identifier) @type
  "="
  [
    (struct_declaration)
    (enum_declaration)
    (union_declaration)
    (opaque_declaration)
  ])

[
  (builtin_type)
  "anyframe"
] @type.builtin

; Constants
((identifier) @constant
  (#match? @constant "^[A-Z][A-Z_0-9]+$"))

[
  "null"
  "unreachable"
  "undefined"
] @constant.builtin

(field_expression
  .
  member: (identifier) @constant)

(enum_declaration
  (container_field
    type: (identifier) @constant))

; Labels
(block_label (identifier) @label)

(break_label (identifier) @label)

; Fields
(field_initializer
  .
  (identifier) @variable.member)

(field_expression
  (_)
  member: (identifier) @variable.member)

(container_field
  name: (identifier) @variable.member)

(initializer_list
  (assignment_expression
      left: (field_expression
              .
              member: (identifier) @variable.member)))

; Functions
(builtin_identifier) @function.builtin

(call_expression
  function: (identifier) @function)

(call_expression
  function: (field_expression
    member: (identifier) @function.method))

(function_declaration
  name: (identifier) @function)

; Modules
(variable_declaration
  (identifier) @module
  (builtin_function
    (builtin_identifier) @keyword
    (#any-of? @keyword "@import" "@cImport")))

; Builtins
[
  "c"
  "..."
] @variable.builtin

((identifier) @variable.builtin
  (#eq? @variable.builtin "_"))

(calling_convention
  (identifier) @variable.builtin)

; Keywords
[
  "asm"
  "defer"
  "errdefer"
  "test"
  "error"
  "const"
  "var"
  "struct"
  "union"
  "enum"
  "opaque"
  "async"
  "await"
  "suspend"
  "nosuspend"
  "resume"
  "fn"
  "and"
  "or"
  "orelse"
  "return"
  "if"
  "else"
  "switch"
  "for"
  "while"
  "break"
  "continue"
  "usingnamespace"
  "export"
  "try"
  "catch"
  "volatile"
  "allowzero"
  "noalias"
  "addrspace"
  "align"
  "callconv"
  "linksection"
  "pub"
  "inline"
  "noinline"
  "extern"
  "comptime"
  "packed"
  "threadlocal"
] @keyword

; Operators
[
  "="
  "*="
  "*%="
  "*|="
  "/="
  "%="
  "+="
  "+%="
  "+|="
  "-="
  "-%="
  "-|="
  "<<="
  "<<|="
  ">>="
  "&="
  "^="
  "|="
  "!"
  "~"
  "-"
  "-%"
  "&"
  "=="
  "!="
  ">"
  ">="
  "<="
  "<"
  "^"
  "|"
  "<<"
  ">>"
  "<<|"
  "+"
  "++"
  "+%"
  "+|"
  "*"
  "/"
  "%"
  "**"
  "*%"
  "*|"
  "||"
  ".*"
  ".?"
  "?"
  ".."
] @operator

; Literals
(character) @string.special

([
  (string)
  (multiline_string)
] @string
  (#set! "priority" 95))

(integer) @number

(float) @number

(boolean) @constant.builtin

(escape_sequence) @string.special

; Punctuation
[
  "["
  "]"
  "("
  ")"
  "{"
  "}"
] @punctuation.bracket

[
  ";"
  "."
  ","
  ":"
  "=>"
  "->"
] @punctuation.delimiter

(payload "|" @punctuation.bracket)

; Comments
(comment) @comment
"#;

pub const C_HIGHLIGHTS: &str = r##"
; Comments
(comment) @comment

; Strings and literals
(string_literal) @string
(system_lib_string) @string
(char_literal) @string
(number_literal) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
((identifier) @constant
 (#match? @constant "^[A-Z][A-Z0-9_]*$"))

; Types
(type_identifier) @type
(primitive_type) @type.builtin
(sized_type_specifier) @type.builtin

; Fields
(field_identifier) @variable.member

; Labels
(statement_identifier) @label

; Functions
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function.method))
(function_declarator declarator: (identifier) @function)
(function_declarator declarator: (field_identifier) @function.method)
(preproc_function_def name: (identifier) @function.macro)

; Preprocessor directives
"#define" @function.macro
"#include" @function.macro
"#if" @function.macro
"#ifdef" @function.macro
"#ifndef" @function.macro
"#else" @function.macro
"#elif" @function.macro
"#endif" @function.macro
(preproc_directive) @function.macro

; Keywords
"break" @keyword
"case" @keyword
"const" @keyword
"continue" @keyword
"default" @keyword
"do" @keyword
"else" @keyword
"enum" @keyword
"extern" @keyword
"for" @keyword
"goto" @keyword
"if" @keyword
"inline" @keyword
"register" @keyword
"restrict" @keyword
"return" @keyword
"sizeof" @keyword
"static" @keyword
"struct" @keyword
"switch" @keyword
"typedef" @keyword
"union" @keyword
"volatile" @keyword
"while" @keyword

; Operators
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"%" @operator
"=" @operator
"==" @operator
"!=" @operator
"<" @operator
">" @operator
"<=" @operator
">=" @operator
"&&" @operator
"||" @operator
"!" @operator
"&" @operator
"|" @operator
"^" @operator
"~" @operator
"<<" @operator
">>" @operator
"+=" @operator
"-=" @operator
"*=" @operator
"/=" @operator
"++" @operator
"--" @operator
"->" @operator
"?" @operator

; Punctuation
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"." @punctuation.delimiter
"," @punctuation.delimiter
";" @punctuation.delimiter
":" @punctuation.delimiter
"##;

pub const CPP_HIGHLIGHTS: &str = r##"
; Comments
(comment) @comment

; Strings and literals
(string_literal) @string
(raw_string_literal) @string
(system_lib_string) @string
(char_literal) @string
(number_literal) @number
(true) @constant.builtin
(false) @constant.builtin
(null) @constant.builtin
((identifier) @constant
 (#match? @constant "^[A-Z][A-Z0-9_]*$"))

; Types
(type_identifier) @type
(primitive_type) @type.builtin
(sized_type_specifier) @type.builtin
(auto) @type.builtin
((namespace_identifier) @type
 (#match? @type "^[A-Z]"))
(namespace_identifier) @module

; Fields
(field_identifier) @variable.member

; Special variables
(this) @variable.builtin

; Functions
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function.method))
(call_expression function: (qualified_identifier name: (identifier) @function))
(template_function name: (identifier) @function)
(template_method name: (field_identifier) @function.method)
(function_declarator declarator: (identifier) @function)
(function_declarator declarator: (field_identifier) @function.method)
(function_declarator declarator: (qualified_identifier name: (identifier) @function))
(preproc_function_def name: (identifier) @function.macro)

; Preprocessor directives
"#define" @function.macro
"#include" @function.macro
"#if" @function.macro
"#ifdef" @function.macro
"#ifndef" @function.macro
"#else" @function.macro
"#elif" @function.macro
"#endif" @function.macro
(preproc_directive) @function.macro

; Keywords
"break" @keyword
"case" @keyword
"catch" @keyword
"class" @keyword
"co_await" @keyword
"co_return" @keyword
"co_yield" @keyword
"concept" @keyword
"const" @keyword
"constexpr" @keyword
"consteval" @keyword
"constinit" @keyword
"continue" @keyword
"decltype" @keyword
"default" @keyword
"delete" @keyword
"do" @keyword
"else" @keyword
"enum" @keyword
"explicit" @keyword
"extern" @keyword
"final" @keyword
"for" @keyword
"friend" @keyword
"goto" @keyword
"if" @keyword
"inline" @keyword
"mutable" @keyword
"namespace" @keyword
"new" @keyword
"noexcept" @keyword
"operator" @keyword
"override" @keyword
"private" @keyword
"protected" @keyword
"public" @keyword
"register" @keyword
"requires" @keyword
"return" @keyword
"sizeof" @keyword
"static" @keyword
"static_assert" @keyword
"struct" @keyword
"switch" @keyword
"template" @keyword
"throw" @keyword
"try" @keyword
"typedef" @keyword
"typename" @keyword
"union" @keyword
"using" @keyword
"virtual" @keyword
"volatile" @keyword
"while" @keyword

; Operators
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"%" @operator
"=" @operator
"==" @operator
"!=" @operator
"<" @operator
">" @operator
"<=" @operator
">=" @operator
"&&" @operator
"||" @operator
"!" @operator
"&" @operator
"|" @operator
"^" @operator
"~" @operator
"<<" @operator
">>" @operator
"+=" @operator
"-=" @operator
"*=" @operator
"/=" @operator
"++" @operator
"--" @operator
"->" @operator
"?" @operator

; Punctuation
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"::" @punctuation.delimiter
"." @punctuation.delimiter
"," @punctuation.delimiter
";" @punctuation.delimiter
":" @punctuation.delimiter
"##;

pub const KOTLIN_HIGHLIGHTS: &str = r#"
; Comments
(line_comment) @comment
(block_comment) @comment
(shebang) @comment

; Strings and characters
(string_content) @string
(character_literal) @string
"\"" @string
"\"\"\"" @string
"\"\"\"\"" @string
(escape_sequence) @string.special
(interpolation "$" @punctuation.delimiter)
(interpolation "${" @punctuation.bracket "}" @punctuation.bracket)

; Numbers and built-in constants
(number_literal) @number
(float_literal) @number
((identifier) @constant.builtin
 (#any-of? @constant.builtin "true" "false" "null"))
((identifier) @constant
 (#match? @constant "^[A-Z][A-Z0-9_]+$"))

; Built-in variables and labels
(this_expression) @variable.builtin
(super_expression) @variable.builtin
(label) @label
(return_expression label: (identifier) @label)

; Packages and imports
(package_header (qualified_identifier (identifier) @module))
(import (qualified_identifier (identifier) @module))
((import (qualified_identifier (identifier) @type))
 (#match? @type "^[A-Z]"))
(import "as" (identifier) @type)

; Types
(class_declaration name: (identifier) @type)
(object_declaration name: (identifier) @type)
(companion_object name: (identifier) @type)
(type_alias type: (identifier) @type)
(type_parameter (identifier) @type)
(type_constraint (identifier) @type)
(user_type (identifier) @type)
(enum_entry (identifier) @constant)
"dynamic" @type.builtin

; Annotations
(annotation
  "@" @attribute
  (user_type (identifier) @attribute))
(annotation
  "@" @attribute
  (constructor_invocation (user_type (identifier) @attribute)))
(annotation (use_site_target) @attribute)
(file_annotation
  "@" @attribute
  "file" @attribute
  (user_type (identifier) @attribute))
(file_annotation
  "@" @attribute
  "file" @attribute
  (constructor_invocation (user_type (identifier) @attribute)))

; Parameters and properties
(parameter (identifier) @variable.parameter)
(class_parameter (identifier) @variable.parameter . ":")
(class_parameter ["val" "var"] . (identifier) @variable.member . ":")
(value_argument (identifier) @variable.parameter "=")
(class_body (property_declaration (variable_declaration (identifier) @variable.member)))
((navigation_expression . (identifier) @type)
 (#match? @type "^[A-Z][a-zA-Z0-9_]*[a-z]"))
(navigation_expression (identifier) @variable.member .)

; Functions and calls
(function_declaration name: (identifier) @function)
(class_body (function_declaration name: (identifier) @function.method))
(call_expression (identifier) @function)
(call_expression (navigation_expression (identifier) @function.method .))
(infix_expression . (_) . (identifier) @function.method)
(callable_reference "::" (identifier) @function)

; Modifiers and keywords
(class_modifier) @keyword
(function_modifier) @keyword
(property_modifier) @keyword
(visibility_modifier) @keyword
(inheritance_modifier) @keyword
(member_modifier) @keyword
(parameter_modifier) @keyword
(reification_modifier) @keyword
(platform_modifier) @keyword
(variance_modifier) @keyword
(type_modifiers "suspend" @keyword)
(primary_constructor "constructor" @keyword)
(secondary_constructor "constructor" @keyword)
(getter "get" @keyword)
(setter "set" @keyword)

[
  "package"
  "import"
  "as"
  "as?"
  "class"
  "interface"
  "object"
  "companion"
  "fun"
  "val"
  "var"
  "typealias"
  "init"
  "by"
  "where"
  "if"
  "else"
  "when"
  "for"
  "in"
  "!in"
  "while"
  "do"
  "try"
  "catch"
  "finally"
  "return"
  "return@"
  "throw"
  "is"
  "!is"
] @keyword

((identifier) @keyword
 (#any-of? @keyword "break" "continue"))

; Operators
[
  "="
  "+="
  "-="
  "*="
  "/="
  "%="
  "+"
  "-"
  "*"
  "/"
  "%"
  "++"
  "--"
  "!"
  "!!"
  "||"
  "&&"
  "!="
  "!=="
  "=="
  "==="
  ">"
  ">="
  "<="
  "<"
  "?:"
  ".."
  "..<"
  "->"
  "?"
  "&"
] @operator

; Punctuation
[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

(type_arguments ["<" ">"] @punctuation.bracket)
(type_parameters ["<" ">"] @punctuation.bracket)

[
  ","
  ";"
  "."
  "?."
  "::"
  ":"
] @punctuation.delimiter
"#;

/*
Portions of `SWIFT_HIGHLIGHTS` are adapted from tree-sitter-swift 0.7.8
`queries/highlights.scm` and remapped to Lumiere's supported capture names.

Upstream project: https://github.com/alex-pinkus/tree-sitter-swift

MIT License

Copyright (c) 2021 alex-pinkus

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
pub const SWIFT_HIGHLIGHTS: &str = r#"
[
  "."
  ";"
  ":"
  ","
] @punctuation.delimiter

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

; Identifiers
(type_identifier) @type

[
  (self_expression)
  (super_expression)
] @variable.builtin

; Keywords
[
  "func"
  "deinit"
  "macro"
] @keyword

[
  "public"
  "private"
  "internal"
  "fileprivate"
  "infix"
  "postfix"
  "prefix"
  "mutating"
  "nonmutating"
  "static"
  "dynamic"
  "optional"
  "distributed"
  "inout"
  "@escaping"
  "@autoclosure"
] @keyword

[
  (visibility_modifier)
  (member_modifier)
  (function_modifier)
  (property_modifier)
  (parameter_modifier)
  (inheritance_modifier)
  (property_behavior_modifier)
  (mutation_modifier)
] @keyword

(simple_identifier) @variable

(module_selector) @module

(function_declaration
  name: (simple_identifier) @function.method)

(protocol_function_declaration
  name: (simple_identifier) @function.method)

(init_declaration
  "init" @constructor)

(parameter
  external_name: (simple_identifier) @variable.parameter)

(parameter
  name: (simple_identifier) @variable.parameter)

(type_parameter
  (type_identifier) @variable.parameter)

(inheritance_constraint
  (identifier
    (simple_identifier) @variable.parameter))

(equality_constraint
  (identifier
    (simple_identifier) @variable.parameter))

[
  "protocol"
  "extension"
  "indirect"
  "nonisolated"
  "override"
  "convenience"
  "required"
  "associatedtype"
  "precedencegroup"
  "operator"
  "some"
  "any"
  "weak"
  "unowned"
  "unowned(safe)"
  "unowned(unsafe)"
  "didSet"
  "willSet"
  "get"
  "_modify"
  "borrow"
  "mutate"
  "_read"
  "yielding"
  "subscript"
  "let"
  "var"
  "is"
  "as"
  "as?"
  "as!"
  "case"
  "fallthrough"
  "yield"
  (throws)
  (where_keyword)
  (default_keyword)
  (getter_specifier)
  (setter_specifier)
  (modify_specifier)
  (else)
  (as_operator)
] @keyword

[
  "enum"
  "struct"
  "class"
  "typealias"
] @keyword

[
  "async"
  "await"
] @keyword

"import" @keyword

[
  "for"
  "while"
  "repeat"
  "continue"
  "break"
] @keyword

[
  "guard"
  "if"
  "switch"
] @keyword

"return" @keyword

[
  "do"
  "try"
  (try_operator)
  (throw_keyword)
  (catch_keyword)
] @keyword

"init" @constructor

"self" @variable.builtin

[
  "true"
  "false"
] @constant.builtin

; Keywords that are matched in context
(for_statement
  "in" @keyword)

(lambda_literal
  "in" @keyword)

(class_declaration
  declaration_kind: "actor" @keyword)

(unsafe_expression
  "unsafe" @keyword)

[
  (type_parameter_pack
    "each" @keyword)
  (value_parameter_pack
    "each" @keyword)
]

(discard_statement
  "discard" @keyword)

(consume_expression
  [
    "consume"
    "copy"
  ] @keyword)

; Incomplete code, where the surrounding node may be missing
(ERROR
  "actor" @keyword)

(ERROR
  [
    "in"
  ] @keyword)

(shebang_line) @keyword

(class_body
  (property_declaration
    (pattern
      (simple_identifier) @variable.member)))

(protocol_property_declaration
  (pattern
    (simple_identifier) @variable.member))

(navigation_expression
  (navigation_suffix
    (simple_identifier) @variable.member))

(value_argument
  name: (value_argument_label
    (simple_identifier) @variable.member))

(modifiers
  (attribute
    "@" @attribute
    (user_type
      (type_identifier) @attribute)))

; Function calls
(call_expression
  (simple_identifier) @function)

(call_expression
  (navigation_expression
    (navigation_suffix
      (simple_identifier) @function)))

(call_expression
  (prefix_expression
    (simple_identifier) @function))

(call_expression
  (scoped_identifier
    (simple_identifier) @function))

((navigation_expression
  (simple_identifier) @type)
  (#match? @type "^[A-Z]"))

(directive) @keyword

[
  (diagnostic)
  (availability_condition)
  (playground_literal)
  (key_path_string_expression)
  (selector_expression)
  (external_macro_definition)
] @function.macro

(special_literal) @constant

(ternary_expression
  [
    "?"
    ":"
  ] @keyword)

(statement_label) @label

; Comments
[
  (comment)
  (multiline_comment)
] @comment

; String literals
(line_str_text) @string

(str_escaped_char) @string.special

(multi_line_str_text) @string

(raw_str_part) @string

(raw_str_end_part) @string

(line_string_literal
  [
    "\\("
    ")"
  ] @punctuation)

(multi_line_string_literal
  [
    "\\("
    ")"
  ] @punctuation)

(raw_str_interpolation
  [
    (raw_str_interpolation_start)
    ")"
  ] @punctuation)

[
  "\""
  "\"\"\""
] @string

; Basic literals
[
  (integer_literal)
  (hex_literal)
  (oct_literal)
  (bin_literal)
] @number

(real_literal) @number

(boolean_literal) @constant.builtin

(nil_literal) @constant.builtin

; Regex literals
(regex_literal) @string.special

; Operators
(custom_operator) @operator

[
  "+"
  "-"
  "*"
  "/"
  "%"
  "="
  "+="
  "-="
  "*="
  "/="
  "<"
  ">"
  "<<"
  ">>"
  "<="
  ">="
  "++"
  "--"
  "^"
  "&"
  "&&"
  "|"
  "||"
  "~"
  "%="
  "!="
  "!=="
  "=="
  "==="
  "?"
  "??"
  "->"
  "..<"
  "..."
  (bang)
] @operator

(type_arguments
  [
    "<"
    ">"
  ] @punctuation.bracket)
"#;
