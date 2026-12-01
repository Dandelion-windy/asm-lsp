#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        path::PathBuf,
        str::FromStr,
    };

    use anyhow::Result;
    use lsp_textdocument::FullTextDocument;
    use lsp_types::{
        CompletionContext, CompletionItemKind, CompletionParams, CompletionTriggerKind,
        DidOpenTextDocumentParams, HoverContents, HoverParams, MarkupContent, MarkupKind,
        PartialResultParams, Position, TextDocumentIdentifier, TextDocumentItem,
        TextDocumentPositionParams, Uri, WorkDoneProgressParams,
    };
    use tree_sitter::Parser;

    use crate::{
        Arch, Assembler, BINCODE_CFG, Config, ConfigOptions, Directive, DocumentStore, Instruction,
        Register, ServerStore, TreeEntry, get_comp_resp, get_completes, get_hover_resp,
        get_word_from_pos_params,
        parser::{
            populate_avr_directives, populate_avr_instructions,
            populate_masm_nasm_fasm_directives,
        },
        populate_name_to_directive_map, populate_name_to_instruction_map,
        populate_name_to_register_map, populate_registers,
    };

    const fn empty_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::None,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions {
                compiler: None,
                compile_flags_txt: None,
                diagnostics: None,
                default_diagnostics: None,
            }),
        }
    }

    fn avr_arch_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::None,
            instruction_set: Arch::Avr,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn avr_assembler_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::Avr,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn arm_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::None,
            instruction_set: Arch::ARM,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn riscv_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::None,
            instruction_set: Arch::RISCV,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn x86_x86_64_test_config() -> Config {
        Config {
            version: None,
            // HACK: The Gas or Go assembler must be enabled for this test
            // config, as filtering later on removes any x86/x86-64
            // instructions without any `form` fields that match one of
            // those assemblers. Currently, the tests are written with the
            // expectation of Gas being enbabled and Go disabled
            assembler: Assembler::Gas,
            instruction_set: Arch::X86_AND_X86_64,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn gas_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::Gas,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn masm_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::Masm,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn nasm_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::Nasm,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn fasm_test_config() -> Config {
        Config {
            version: None,
            assembler: Assembler::Fasm,
            instruction_set: Arch::None,
            opts: Some(ConfigOptions::default()),
        }
    }

    #[derive(Debug)]
    struct GlobalInfo {
        x86_instructions: Vec<Instruction>,
        x86_64_instructions: Vec<Instruction>,
        x86_registers: Vec<Register>,
        x86_64_registers: Vec<Register>,
        arm_instructions: Vec<Instruction>,
        arm_registers: Vec<Register>,
        arm64_instructions: Vec<Instruction>,
        arm64_registers: Vec<Register>,
        riscv_instructions: Vec<Instruction>,
        riscv_registers: Vec<Register>,
        avr_instructions: Vec<Instruction>,
        avr_registers: Vec<Register>,
        gas_directives: Vec<Directive>,
        masm_directives: Vec<Directive>,
        nasm_directives: Vec<Directive>,
        avr_directives: Vec<Directive>,
        fasm_directives: Vec<Directive>,
    }

    impl GlobalInfo {
        const fn new() -> Self {
            Self {
                x86_instructions: Vec::new(),
                x86_64_instructions: Vec::new(),
                x86_registers: Vec::new(),
                x86_64_registers: Vec::new(),
                arm_instructions: Vec::new(),
                arm_registers: Vec::new(),
                arm64_instructions: Vec::new(),
                arm64_registers: Vec::new(),
                riscv_instructions: Vec::new(),
                riscv_registers: Vec::new(),
                avr_instructions: Vec::new(),
                avr_registers: Vec::new(),
                gas_directives: Vec::new(),
                masm_directives: Vec::new(),
                nasm_directives: Vec::new(),
                avr_directives: Vec::new(),
                fasm_directives: Vec::new(),
            }
        }
    }

    fn init_global_info(config: &Config) -> Result<GlobalInfo> {
        let mut info = GlobalInfo::new();

        info.x86_instructions = if config.is_isa_enabled(Arch::X86) {
            let x86_instrs = include_bytes!("serialized/opcodes/x86");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(x86_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.x86_64_instructions = if config.is_isa_enabled(Arch::X86_64) {
            let x86_64_instrs = include_bytes!("serialized/opcodes/x86_64");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(x86_64_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.arm_instructions = if config.is_isa_enabled(Arch::ARM) {
            let arm_instrs = include_bytes!("serialized/opcodes/arm");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(arm_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.arm64_instructions = if config.is_isa_enabled(Arch::ARM64) {
            let arm64_instrs = include_bytes!("serialized/opcodes/arm64");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(arm64_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.riscv_instructions = if config.is_isa_enabled(Arch::RISCV) {
            let riscv_instrs = include_bytes!("serialized/opcodes/riscv");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(riscv_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.avr_instructions = if config.is_isa_enabled(Arch::Avr) {
            let avr_instrs = include_bytes!("serialized/opcodes/avr");
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(avr_instrs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.x86_registers = if config.is_isa_enabled(Arch::X86) {
            let regs_x86 = include_bytes!("serialized/registers/x86");
            bincode::borrow_decode_from_slice(regs_x86, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.x86_64_registers = if config.is_isa_enabled(Arch::X86_64) {
            let regs_x86_64 = include_bytes!("serialized/registers/x86_64");
            bincode::borrow_decode_from_slice(regs_x86_64, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.arm_registers = if config.is_isa_enabled(Arch::ARM) {
            let regs_arm = include_bytes!("serialized/registers/arm");
            bincode::borrow_decode_from_slice(regs_arm, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.arm64_registers = if config.is_isa_enabled(Arch::ARM64) {
            let regs_arm64 = include_bytes!("serialized/registers/arm64");
            bincode::borrow_decode_from_slice(regs_arm64, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.riscv_registers = if config.is_isa_enabled(Arch::RISCV) {
            let regs_riscv = include_bytes!("serialized/registers/riscv");
            bincode::borrow_decode_from_slice(regs_riscv, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.avr_registers = if config.is_isa_enabled(Arch::Avr) {
            let regs_avr = include_bytes!("serialized/registers/avr");
            bincode::borrow_decode_from_slice(regs_avr, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.gas_directives = if config.is_assembler_enabled(Assembler::Gas) {
            let gas_dirs = include_bytes!("serialized/directives/gas");
            bincode::borrow_decode_from_slice(gas_dirs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.masm_directives = if config.is_assembler_enabled(Assembler::Masm) {
            let masm_dirs = include_bytes!("serialized/directives/masm");
            bincode::borrow_decode_from_slice(masm_dirs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.nasm_directives = if config.is_assembler_enabled(Assembler::Nasm) {
            let nasm_dirs = include_bytes!("serialized/directives/nasm");
            bincode::borrow_decode_from_slice(nasm_dirs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.avr_directives = if config.is_assembler_enabled(Assembler::Avr) {
            let avr_dirs = include_bytes!("serialized/directives/avr");
            bincode::borrow_decode_from_slice(avr_dirs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        info.fasm_directives = if config.is_assembler_enabled(Assembler::Fasm) {
            let fasm_dirs = include_bytes!("serialized/directives/fasm");
            bincode::borrow_decode_from_slice(fasm_dirs, BINCODE_CFG)?.0
        } else {
            Vec::new()
        };

        Ok(info)
    }

    fn init_test_store(info: &GlobalInfo) -> ServerStore {
        let mut store = ServerStore::default();

        populate_name_to_instruction_map(
            Arch::X86,
            &info.x86_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_instruction_map(
            Arch::X86_64,
            &info.x86_64_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_instruction_map(
            Arch::ARM,
            &info.arm_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_instruction_map(
            Arch::ARM64,
            &info.arm64_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_instruction_map(
            Arch::RISCV,
            &info.riscv_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_instruction_map(
            Arch::Avr,
            &info.avr_instructions,
            &mut store.names_to_info.instructions,
        );

        populate_name_to_register_map(
            Arch::X86,
            &info.x86_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_register_map(
            Arch::X86_64,
            &info.x86_64_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_register_map(
            Arch::ARM,
            &info.arm_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_register_map(
            Arch::ARM64,
            &info.arm64_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_register_map(
            Arch::RISCV,
            &info.riscv_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_register_map(
            Arch::Avr,
            &info.avr_registers,
            &mut store.names_to_info.registers,
        );

        populate_name_to_directive_map(
            Assembler::Gas,
            &info.gas_directives,
            &mut store.names_to_info.directives,
        );

        populate_name_to_directive_map(
            Assembler::Masm,
            &info.masm_directives,
            &mut store.names_to_info.directives,
        );

        populate_name_to_directive_map(
            Assembler::Nasm,
            &info.nasm_directives,
            &mut store.names_to_info.directives,
        );

        populate_name_to_directive_map(
            Assembler::Avr,
            &info.avr_directives,
            &mut store.names_to_info.directives,
        );

        populate_name_to_directive_map(
            Assembler::Fasm,
            &info.fasm_directives,
            &mut store.names_to_info.directives,
        );

        store.completion_items.instructions = get_completes(
            &store.names_to_info.instructions,
            Some(CompletionItemKind::OPERATOR),
        );

        store.completion_items.registers = get_completes(
            &store.names_to_info.registers,
            Some(CompletionItemKind::VARIABLE),
        );

        store.completion_items.directives = get_completes(
            &store.names_to_info.directives,
            Some(CompletionItemKind::OPERATOR),
        );

        store
    }

    fn test_hover(source: &str, expected: &str, config: &Config) {
        let info = init_global_info(config).expect("Failed to load info");
        let store = init_test_store(&info);

        let mut position: Option<Position> = None;
        for (line_num, line) in source.lines().enumerate() {
            if let Some((idx, _)) = line.match_indices("<cursor>").next() {
                position = Some(Position {
                    line: line_num as u32,
                    character: idx as u32,
                });
                break;
            }
        }

        let source_code = source.replace("<cursor>", "");
        let curr_doc = Some(FullTextDocument::new(
            "asm".to_string(),
            0,
            source_code.clone(),
        ));
        let uri: Uri = Uri::from_str("file://").unwrap();

        let mut doc_store = DocumentStore::new();
        // mock the didOpen notification to insert a new document
        let method = "textDocument/didOpen";
        let did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: source_code.clone(),
            },
        };
        let params = serde_json::to_value(did_open_params).unwrap();
        doc_store.text_store.listen(method, &params);

        let pos_params = TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: position.expect("No <cursor> marker found"),
        };

        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_asm::language()).unwrap();
        let tree = parser.parse(&source_code, None);
        let tree_entry = TreeEntry { tree, parser };
        doc_store.tree_store.insert(uri, tree_entry);

        let hover_params = HoverParams {
            text_document_position_params: pos_params.clone(),
            work_done_progress_params: WorkDoneProgressParams {
                work_done_token: None,
            },
        };

        let (word, cursor_offset) = curr_doc.as_ref().map_or_else(
            || {
                panic!("No document");
            },
            |doc| get_word_from_pos_params(doc, &pos_params),
        );

        let resp = get_hover_resp(
            &hover_params,
            config,
            word,
            cursor_offset,
            &mut doc_store,
            &store,
        )
        .expect("Received empty hover response");

        if let HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: resp_text,
        }) = resp.contents
        {
            let cleaned = resp_text
                .replace("\n\n\n\n", "\n\n") // HACK:: not sure what's going on here...
                .replace("\n\n\n", "\n\n"); // ...or here
            assert_eq!(expected, cleaned);
        } else {
            panic!("Invalid hover response contents: {:?}", resp.contents);
        }
    }

    fn test_autocomplete(
        source: &str,
        config: &Config,
        expected_kind: CompletionItemKind,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let info = init_global_info(config).expect("Failed to load info");
        let globals = init_test_store(&info);

        let source_code = source.replace("<cursor>", "");

        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_asm::language()).unwrap();
        let tree = parser.parse(&source_code, None);
        let mut tree_entry = TreeEntry { tree, parser };

        let mut position: Option<Position> = None;
        for (line_num, line) in source.lines().enumerate() {
            if let Some((idx, _)) = line.match_indices("<cursor>").next() {
                position = Some(Position {
                    line: line_num as u32,
                    character: idx as u32,
                });
                break;
            }
        }

        let pos_params = TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: Uri::from_str("file://").unwrap(),
            },
            position: position.expect("No <cursor> marker found"),
        };

        let comp_ctx = CompletionContext {
            trigger_kind,
            trigger_character,
        };

        let params = CompletionParams {
            text_document_position: pos_params,
            work_done_progress_params: WorkDoneProgressParams {
                work_done_token: None,
            },
            partial_result_params: PartialResultParams {
                partial_result_token: None,
            },
            context: Some(comp_ctx),
        };

        let resp = get_comp_resp(
            &source_code,
            &mut tree_entry,
            &params,
            config,
            &globals.completion_items,
        )
        .expect("Received empty completion response");

        // - We currently have a very course-grained approach to completions,
        // - We just send all of the appropriate items (e.g. all instructions, all
        // registers, or all directives) and let the editor's lsp client sort out
        // which to display/ in what order
        // - Given this, we won't check for equality for all of the expected items,
        // but instead just that
        //      1) There are some items
        //      2) Said items are of the right type
        // NOTE: Both instructions and directives use the OPERATOR complection type,
        // so another means of verification should be added here
        assert!(!resp.items.is_empty());
        for comp in &resp.items {
            assert!(comp.kind == Some(expected_kind));
        }
    }

    fn test_register_autocomplete(
        source: &str,
        config: &Config,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let expected_kind = CompletionItemKind::VARIABLE;
        test_autocomplete(
            source,
            config,
            expected_kind,
            trigger_kind,
            trigger_character,
        );
    }

    fn test_instruction_autocomplete(
        source: &str,
        config: &Config,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let expected_kind = CompletionItemKind::OPERATOR;
        test_autocomplete(
            source,
            config,
            expected_kind,
            trigger_kind,
            trigger_character,
        );
    }

    fn test_directive_autocomplete(
        source: &str,
        config: &Config,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let expected_kind = CompletionItemKind::OPERATOR;
        test_autocomplete(
            source,
            config,
            expected_kind,
            trigger_kind,
            trigger_character,
        );
    }

    fn test_label_autocomplete(
        source: &str,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let expected_kind = CompletionItemKind::VARIABLE;
        test_autocomplete(
            source,
            &empty_test_config(),
            expected_kind,
            trigger_kind,
            trigger_character,
        );
    }

    /**************************************************************************
     * Fasm Tests
     *************************************************************************/
    #[test]
    fn handle_hover_fasm_it_provides_dir_info_1() {
        test_hover(
            "for<cursor>mat ELF64 executable 3",
            "format [fasm]
The format directive followed by the format identifier allows to select the output format. This directive should be put at the beginning of the source. It can always be followed in the same line by the as keyword and the quoted string specifying the default file extension for the output file. Unless the output file name was specified from the command line, assembler will use this extension when generating the output file.",
            &fasm_test_config()
        );
    }
    #[test]
    fn handle_hover_fasm_it_provides_dir_info_2() {
        test_hover(
            "segm<cursor>ent readable executable",
            "segment [fasm]
The segment directive defines a new segment, it should be followed by label, which value will be the number of defined segment, optionally use16 or use32 word can follow to specify whether code in this segment should be 16-bit or 32-bit. The origin of segment is aligned to paragraph (16 bytes). All the labels defined then will have values relative to the beginning of this segment.",
            &fasm_test_config()
        );
    }
    #[test]
    fn handle_hover_fasm_it_provides_dir_info_3() {
        test_hover(
            "segm<ent readable execu<cursor>table",
            "executable [fasm]
Flag for the section directive.",
            &fasm_test_config(),
        );
    }
    #[test]
    fn handle_autocomplete_fasm_it_provides_dir_comps_1() {
        test_directive_autocomplete(
            "for<cursor>",
            &fasm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_fasm_it_provides_dir_comps_2() {
        test_directive_autocomplete(
            "ent<cursor>",
            &fasm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_fasm_it_provides_dir_comps_3() {
        test_directive_autocomplete(
            "seg<cursor>",
            &fasm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    /**************************************************************************
     * AVR Tests
     *************************************************************************/
    #[test]
    fn handle_hover_avr_arch_it_provides_reg_info_1() {
        test_hover(
            "ldi     r1<cursor>6,0xC0",
            "R16 [AVR]
General purpose register 16. Mapped to address 0x10.

Type: General Purpose Register
Width: 8 bits",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_hover_avr_arch_it_provides_reg_info_2() {
        test_hover(
            "clr r<cursor>17",
            "R17 [AVR]
General purpose register 17. Mapped to address 0x11.

Type: General Purpose Register
Width: 8 bits",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_hover_avr_arch_it_provides_reg_info_3() {
        test_hover(
            "x<cursor>",
            "X [AVR]
General purpose X-register. Low byte is r26 and high byte is r27.

Type: General Purpose Register
Width: 16 bits",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_hover_avr_arch_it_provides_instr_info_1() {
        test_hover(
            "ld<cursor>i     r16,0xC0",
            "ldi [AVR]

## Forms

- *AVR*: LDI (All)

  + [Rd]
  + [K]

Load Immediate

I T H S V N Z C
- - - - - - - -

Timing: AVRE: 1 | AVRXM: 1 | AVRXT: 1 | AVRRC: 1
",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_hover_avr_arch_it_provides_instr_info_2() {
        test_hover(
            "c<cursor>lr r17",
            "clr [AVR]

## Forms

- *AVR*: CLR (All)

  + [Rd]

Clear Register

I T H S V N Z C
- - - 0 0 0 - 1

Timing: AVRE: 1 | AVRXM: 1 | AVRXT: 1 | AVRRC: 1
",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_hover_avr_arch_it_provides_instr_info_3() {
        test_hover(
            "   ou<cursor>t 0x25,r16",
            "out [AVR]

## Forms

- *AVR*: OUT (All)

  + [A]
  + [Rr]

Out To I/O Location

I T H S V N Z C
- - - - - - - -

Timing: AVRE: 1 | AVRXM: 1 | AVRXT: 1 | AVRRC: 1
",
            &avr_arch_test_config(),
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_1() {
        test_register_autocomplete(
            "ldi	r<cursor>",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_2() {
        test_register_autocomplete(
            "ldi	r1<cursor>,0xC0",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_3() {
        test_register_autocomplete(
            "fmuls	r16,r1<cursor>",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_1() {
        test_instruction_autocomplete(
            "l<cursor>	r1",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_2() {
        test_instruction_autocomplete(
            "ld<cursor>	r1,0xC0",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_3() {
        test_instruction_autocomplete(
            "f<cursor>	r16,r1",
            &avr_arch_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_no_args() {
        test_directive_autocomplete(
            ".und<cursor>",
            &avr_assembler_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_args_1() {
        test_directive_autocomplete(
            ".or<cursor> 0x120 ; Set SRAM address to hex 120",
            &avr_assembler_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_args_2() {
        test_directive_autocomplete(
            ".incl<cursor> <foo>",
            &avr_assembler_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_hover_avr_assembler_it_provides_dir_info_1() {
        test_hover(
            ".incl<cursor>ude <foo>",
            r#".include [avr]
Include another file.
The INCLUDE directive tells the Assembler to start reading from a specified file. The Assembler then
assembles the specified file until end of file (EOF) or an EXIT directive is encountered. An included file
may contain INCLUDE directives itself. The difference between the two forms is that the first one search
the current directory first, the second one does not.

- .INCLUDE "filename"
- .INCLUDE <filename>"#,
            &avr_assembler_test_config(),
        );
    }

    #[test]
    fn handle_hover_avr_assembler_it_provides_dir_info_2() {
        test_hover(
            ".or<cursor>g 0x0000",
            ".org [avr]
Set program origin.
The ORG directive sets the location counter to an absolute value. The value to set is given as a
parameter. If an ORG directive is given within a Data Segment, then it is the SRAM location counter
which is set, if the directive is given within a Code Segment, then it is the Program memory counter which
is set and if the directive is given within an EEPROM Segment, it is the EEPROM location counter which
is set.
The default values of the Code and the EEPROM location counters are zero, and the default value of the
SRAM location counter is the address immediately following the end of I/O address space (0x60 for
devices without extended I/O, 0x100 or more for devices with extended I/O) when the assembling is
started. Note that the SRAM and EEPROM location counters count bytes whereas the Program memory
location counter counts words. Also note that some devices lack SRAM and/or EEPROM.

- .ORG expression",
            &avr_assembler_test_config(),
        );
    }

    /**************************************************************************
     * RISCV Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_riscv_it_provides_reg_comps_in_existing_reg_arg() {
        test_register_autocomplete(
            "addi a0, x<cursor>, 1",
            &riscv_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_riscv_it_provides_instr_comps_one_character_start() {
        test_instruction_autocomplete(
            "a<cursor>",
            &riscv_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_hover_riscv_it_provides_instr_info_args() {
        test_hover(
            "<cursor>addi a0, x0, 1",
            "addi [riscv]
**Add immediate** (`I`)

Adds an immediate value to the value in rs1, and store the result in rd

**Pseudoinstructions:** `nop`, `mv rd, rs1`

## Templates

 + `addi rd, rs1, imm`",
            &riscv_test_config(),
        );
    }

    #[test]
    fn handle_hover_riscv_it_provides_reg_info() {
        test_hover(
            "addi a0, x<cursor>0, 1",
            "X0 [riscv]
ABI: `zero` — Register x0 is hardwired with all bits equal to 0.

Type: General Purpose Register",
            &riscv_test_config(),
        );
    }

    #[test]
    fn handle_hover_riscv_z_extensions_pseudoinstructions_and_csrs() {
        let cfg = riscv_test_config();
        let mut store = ServerStore::default();
        Arch::RISCV.setup_instructions(&mut store.names_to_info.instructions);
        Arch::RISCV.setup_registers(&mut store.names_to_info.registers);

        let hover_text = |src: &str, col: u32| -> String {
            let uri = Uri::from_str("file:///riscv_z_hover.S").unwrap();
            let mut doc_store = DocumentStore::new();
            crate::handle::handle_did_open_text_document_notification(
                &DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri: uri.clone(),
                        language_id: "riscv".to_string(),
                        version: 0,
                        text: src.to_string(),
                    },
                },
                &mut doc_store,
            );
            let params = HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line: 0, character: col },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            };
            let doc = doc_store.text_store.get_document(&uri).unwrap();
            let (word, offset) = crate::get_word_from_pos_params(doc, &params.text_document_position_params);
            let word = word.to_string();
            let hover = crate::get_hover_resp(&params, &cfg, &word, offset, &mut doc_store, &store)
                .unwrap_or_else(|| panic!("Expected hover for `{word}` in `{src}`"));
            match hover.contents {
                HoverContents::Markup(m) => m.value,
                other => panic!("Expected Markup hover, got {other:?}"),
            }
        };

        // Zicsr pseudoinstructions & real instructions
        let csrw = hover_text("    csrw mtvec, t0\n", 5);
        assert!(csrw.contains("csrw [riscv]") && csrw.contains("Zicsr") && csrw.contains("csrrw x0, csr, rs"));
        let csrr = hover_text("    csrr a0, mcause\n", 5);
        assert!(csrr.contains("csrr [riscv]") && csrr.contains("Zicsr") && csrr.contains("csrrs rd, csr, x0"));
        let csrrw = hover_text("    csrrw t0, mstatus, a0\n", 5);
        assert!(csrrw.contains("csrrw [riscv]") && csrrw.contains("Zicsr"));

        // Other Z-extensions (Zbb, Zba, Zbs, Zicond, Zicbom, Zifencei, Zihintpause, Zacas)
        for (src, col, expected_ext) in [
            ("    clz a0, a1\n", 5, "Zbb"),
            ("    sh1add a0, a1, a2\n", 6, "Zba"),
            ("    bset a0, a1, a2\n", 5, "Zbs"),
            ("    czero.eqz a0, a1, a2\n", 6, "Zicond"),
            ("    cbo.flush (a0)\n", 6, "Zicbom"),
            ("    fence.i\n", 5, "Zifencei"),
            ("    pause\n", 5, "Zihintpause"),
            ("    amocas.w a0, a1, (a2)\n", 6, "Zacas"),
        ] {
            let txt = hover_text(src, col);
            assert!(
                txt.contains(expected_ext),
                "Expected `{expected_ext}` in hover for `{src}`, got:\n{txt}"
            );
        }

        // Standard pseudoinstructions
        for (src, col, needle) in [
            ("    li a0, 42\n", 4, "Load immediate"),
            ("    mv a0, sp\n", 4, "addi rd, rs, 0"),
            ("    ret\n", 4, "jalr x0, 0(x1)"),
            ("    beqz a0, done\n", 5, "beq rs, x0, offset"),
        ] {
            let txt = hover_text(src, col);
            assert!(txt.contains(needle), "Expected `{needle}` in hover for `{src}`, got:\n{txt}");
        }

        // ABI register names & CSR registers
        let reg_a0 = hover_text("    mv a0, sp\n", 7);
        assert!(reg_a0.contains("A0 [riscv]") && reg_a0.contains("x10"));
        let reg_sp = hover_text("    mv a0, sp\n", 11);
        assert!(reg_sp.contains("SP [riscv]") && reg_sp.contains("Stack pointer"));
        let csr_mtvec = hover_text("    csrw mtvec, t0\n", 10);
        assert!(csr_mtvec.contains("MTVEC [riscv]") && csr_mtvec.contains("0x305"));
        let csr_mstatus = hover_text("    csrr t0, mstatus\n", 14);
        assert!(csr_mstatus.contains("MSTATUS [riscv]") && csr_mstatus.contains("0x300"));

        // Signature help for RISC-V (e.g. csrw)
        let sig_src = "    csrw mtvec, t0\n";
        let uri = Uri::from_str("file:///riscv_sig.S").unwrap();
        let mut doc_store = DocumentStore::new();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "riscv".to_string(),
                    version: 0,
                    text: sig_src.to_string(),
                },
            },
            &mut doc_store,
        );
        let sig_params = lsp_types::SignatureHelpParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 0, character: 9 },
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            context: None,
        };
        let tree_entry = doc_store.tree_store.get_mut(&uri).unwrap();
        let sig = crate::get_sig_help_resp(
            sig_src,
            &sig_params,
            &cfg,
            tree_entry,
            &store.names_to_info.instructions,
        )
        .expect("Expected signature help for RISC-V csrw");
        let sig_doc = format!("{:?}", sig.signatures[0].documentation);
        assert!(sig_doc.contains("csrw csr, rs"), "Unexpected sig doc: {sig_doc}");
    }

    /**************************************************************************
     * ARM Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_arm_it_provides_reg_comps_in_existing_reg_arg() {
        test_register_autocomplete(
            "    mov  r<cursor>, #4",
            &arm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_arm_it_provides_instr_comps_one_character_start() {
        test_instruction_autocomplete(
            "m<cursor>",
            &arm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    /**************************************************************************
     * Misc Tests
     *************************************************************************/
    // Labels
    #[test]
    fn handle_autocomplete_it_provides_label_comps_as_instruction_arg() {
        test_label_autocomplete(
            r"
foo:
        mov eax, 0

bar:
        call f<cursor>
            ",
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_hover_gas_it_provides_label_data_1() {
        test_hover(
            r#".LC<cursor>O:
    .string "(a & 0x0F): "
            "#,
            r#"`.string "(a & 0x0F): "`"#,
            &gas_test_config(),
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_label_data_2() {
        test_hover(
            r"data_ite<cursor>ms:
	.long 1, 2, 3
            ",
            r"`.long 1, 2, 3`",
            &gas_test_config(),
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_label_data_3() {
        test_hover(
            r"data_ite<cursor>ms:
	.float 1.1, 2.2, 3.3
            ",
            r"`.float 1.1, 2.2, 3.3`",
            &gas_test_config(),
        );
    }

    // Demangling
    #[test]
    fn handle_hover_it_demangles_cpp_1() {
        test_hover(
            "	call	<cursor>_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc@PLT",
            "std::basic_ostream<char, std::char_traits<char> >& std::operator<< <std::char_traits<char> >(std::basic_ostream<char, std::char_traits<char> >&, char const*)",
            &empty_test_config(),
        );
    }

    #[test]
    fn handle_hover_it_demangles_cpp_2() {
        test_hover(
            "	leaq	_ZSt4c<cursor>out(%rip), %rdi",
            "std::cout",
            &empty_test_config(),
        );
    }

    #[test]
    fn handle_hover_it_demangles_cpp_3() {
        test_hover(
            "	movq	_ZSt4endlIcSt<cursor>11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_@GOTPCREL(%rip), %rax",
            "std::basic_ostream<char, std::char_traits<char> >& std::endl<char, std::char_traits<char> >(std::basic_ostream<char, std::char_traits<char> >&)",
            &empty_test_config(),
        );
    }

    /**************************************************************************
     * x86/x86-64 Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_instr_comps_one_character_start() {
        test_instruction_autocomplete(
            "s<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_after_percent_symbol() {
        test_register_autocomplete(
            "pushq %<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some("%".to_string()),
        );
    }
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_in_existing_reg_arg_1() {
        test_register_autocomplete(
            "pushq %rb<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_in_existing_reg_arg_2() {
        test_register_autocomplete(
            "	movq	%rs<cursor>, %rbp",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_in_existing_reg_arg_3() {
        test_register_autocomplete(
            "	movq	%rsp, %rb<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_in_existing_offset_arg() {
        test_register_autocomplete(
            "	movl	%edi, -20(%r<cursor>)",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_x86_x86_64_it_provides_reg_comps_in_existing_relative_addressing_arg() {
        test_register_autocomplete(
            "	leaq	_ZSt4cout(%ri<cursor>), %rdi",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    fn hover_markdown(source: &str, config: &Config) -> String {
        let info = init_global_info(config).expect("Failed to load info");
        let store = init_test_store(&info);

        let mut position: Option<Position> = None;
        for (line_num, line) in source.lines().enumerate() {
            if let Some((idx, _)) = line.match_indices("<cursor>").next() {
                position = Some(Position {
                    line: line_num as u32,
                    character: idx as u32,
                });
                break;
            }
        }

        let source_code = source.replace("<cursor>", "");
        let curr_doc = FullTextDocument::new("asm".to_string(), 0, source_code.clone());
        let uri: Uri = Uri::from_str("file://").unwrap();

        let mut doc_store = DocumentStore::new();
        let did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: source_code.clone(),
            },
        };
        let params = serde_json::to_value(did_open_params).unwrap();
        doc_store
            .text_store
            .listen("textDocument/didOpen", &params);

        let pos_params = TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: position.expect("No <cursor> marker found"),
        };

        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_asm::language()).unwrap();
        let tree = parser.parse(&source_code, None);
        doc_store.tree_store.insert(uri, TreeEntry { tree, parser });

        let hover_params = HoverParams {
            text_document_position_params: pos_params.clone(),
            work_done_progress_params: WorkDoneProgressParams {
                work_done_token: None,
            },
        };

        let (word, cursor_offset) = get_word_from_pos_params(&curr_doc, &pos_params);
        let resp = get_hover_resp(
            &hover_params,
            config,
            word,
            cursor_offset,
            &mut doc_store,
            &store,
        )
        .expect("Received empty hover response");

        match resp.contents {
            HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }) => value,
            other => panic!("Invalid hover response contents: {other:?}"),
        }
    }

    #[test]
    fn handle_hover_x86_x86_64_it_provides_instr_info_no_args() {
        let md = hover_markdown("<cursor>MOVLPS", &x86_x86_64_test_config());
        assert!(md.contains("movlps [x86/x86-64]"), "Got:\n{md}");
        assert!(
            md.contains("Move Low Packed Single Precision Floating-Point Values"),
            "Got:\n{md}"
        );
        assert!(md.contains("MOVLPS xmm1, m64"), "Got:\n{md}");
        assert!(
            md.contains("https://intel.github.io/SDM/instruction/MOVLPS.html"),
            "Got:\n{md}"
        );
    }

    #[test]
    fn handle_hover_x86_x86_64_it_provides_instr_info_one_reg_arg() {
        let md = hover_markdown("push<cursor>q\t%rbp", &x86_x86_64_test_config());
        assert!(md.contains("push [x86/x86-64]"), "Got:\n{md}");
        assert!(md.contains("Push"), "Got:\n{md}");
        assert!(md.contains("PUSH r/m64"), "Got:\n{md}");
        assert!(md.contains("PUSH r/m32"), "Got:\n{md}");
        assert!(
            md.contains("https://intel.github.io/SDM/instruction/PUSH.html"),
            "Got:\n{md}"
        );
    }

    #[test]
    fn handle_hover_x86_x86_64_it_provides_instr_info_two_reg_args() {
        let md = hover_markdown("\tm<cursor>ovq\t%rsp, %rbp", &x86_x86_64_test_config());
        assert!(md.contains("movq [x86/x86-64]"), "Got:\n{md}");
        assert!(md.contains("Move Quadword"), "Got:\n{md}");
        assert!(md.contains("MOVQ"), "Got:\n{md}");
        assert!(
            md.contains("https://intel.github.io/SDM/instruction/"),
            "Got:\n{md}"
        );
    }

    #[test]
    fn handle_hover_x86_x86_64_it_provides_reg_info_normal() {
        test_hover(
            "	pushq	%r<cursor>bp",
            "RBP [x86]
Stack Base Pointer

Type: General Purpose Register
Width: 64 bits

RBP [x86-64]
Base Pointer (meant for stack frames)

Type: General Purpose Register
Width: 64 bits",
            &x86_x86_64_test_config(),
        );
    }
    #[test]
    fn handle_hover_x86_x86_64_it_provides_reg_info_offset() {
        test_hover(
            "	movl	%edi, -20(%r<cursor>bp)",
            "RBP [x86]
Stack Base Pointer

Type: General Purpose Register
Width: 64 bits

RBP [x86-64]
Base Pointer (meant for stack frames)

Type: General Purpose Register
Width: 64 bits",
            &x86_x86_64_test_config(),
        );
    }
    #[test]
    fn handle_hover_x86_x86_64_it_provies_reg_info_relative_addressing() {
        test_hover(
            "	leaq	_ZSt4cout(%<cursor>rip), %rdi",
            "RIP [x86]
Instruction Pointer

Type: Pointer Register
Width: 64 bits

RIP [x86-64]
Instruction Pointer. Can only be used in RIP-relative addressing.

Type: Pointer Register
Width: 64 bits",
            &x86_x86_64_test_config(),
        );
    }

    /**************************************************************************
     * GAS Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_gas_it_provides_directive_completes_1() {
        test_directive_autocomplete(
            "	.fi<cursor>",
            &gas_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_gas_it_provides_directive_completes_2() {
        test_directive_autocomplete(
            r#"	.fil<cursor>	"a.cpp""#,
            &gas_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_gas_it_provides_directive_completes_3() {
        test_directive_autocomplete(
            ".<cursor>",
            &gas_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
    }

    #[test]
    fn handle_hover_gas_it_provides_directive_info_1() {
        let md = hover_markdown(r#"	.f<cursor>ile	"a.cpp"#, &gas_test_config());
        assert!(md.contains(".file [gas]"), "Got:\n{md}");
        assert!(md.contains("logical file"), "Got:\n{md}");
        assert!(
            md.contains("https://sourceware.org/binutils/docs/as/File.html"),
            "Got:\n{md}"
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_directive_info_2() {
        let md = hover_markdown(".<cursor>text", &gas_test_config());
        assert!(md.contains(".text [gas]"), "Got:\n{md}");
        assert!(md.contains("text subsection"), "Got:\n{md}");
        assert!(
            md.contains("https://sourceware.org/binutils/docs/as/Text.html"),
            "Got:\n{md}"
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_directive_info_3() {
        let md = hover_markdown("	.glob<cursor>l	main", &gas_test_config());
        assert!(md.contains(".globl [gas]"), "Got:\n{md}");
        assert!(md.contains("visible to `ld`"), "Got:\n{md}");
        assert!(
            md.contains("https://sourceware.org/binutils/docs/as/Global.html"),
            "Got:\n{md}"
        );
    }

    /**************************************************************************
     * MASM Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_masm_it_provides_directive_completes_1() {
        test_directive_autocomplete(
            r"	ADD<cursor>",
            &masm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_masm_it_provides_directive_completes_2() {
        test_directive_autocomplete(
            ".ALLOC<cursor>",
            &masm_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
    }
    #[test]
    fn handle_autocomplete_masm_it_provides_directive_completes_3() {
        test_directive_autocomplete(
            ".<cursor>",
            &masm_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
    }

    #[test]
    fn handle_hover_masm_it_provides_directive_info_1() {
        test_hover(
            "add<cursor>R",
            "addr [masm]
Operator used exclusively with INVOKE to pass the address of a variable to a procedure.",
            &masm_test_config(),
        );
    }

    #[test]
    fn handle_hover_masm_it_provides_directive_info_2() {
        test_hover(
            "add<cursor>r",
            "addr [masm]
Operator used exclusively with INVOKE to pass the address of a variable to a procedure.",
            &masm_test_config(),
        );
    }
    #[test]
    fn handle_hover_masm_it_provides_directive_info_3() {
        test_hover(
            ".alloc<cursor>STACK",
            ".allocstack [masm]
MASM64: Generates a UWOP_ALLOC_SMALL or a UWOP_ALLOC_LARGE with the specified size for the current offset in the prologue.",
            &masm_test_config(),
        );
    }

    /**************************************************************************
     * NASM Tests
     *************************************************************************/
    #[test]
    fn handle_autocomplete_nasm_it_provides_directive_completes_1() {
        test_directive_autocomplete(
            r"	EQ<cursor>",
            &nasm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_nasm_it_provides_directive_completes_2() {
        test_directive_autocomplete(
            "%DEF<cursor>",
            &nasm_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some("%".to_string()),
        );
    }

    #[test]
    fn handle_autocomplete_nasm_it_provides_directive_completes_3() {
        test_directive_autocomplete(
            "%<cursor>",
            &nasm_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some("%".to_string()),
        );
    }

    #[test]
    fn handle_hover_nasm_it_provides_directive_info_1() {
        test_hover(
            "EQ<cursor>U",
            "equ [nasm]
EQU defines a symbol to a given constant value: when EQU is used, the source line must contain a label. The action of EQU is to define the given label name to the value of its (only) operand. This definition is absolute, and cannot change later.",
            &nasm_test_config(),
        );
    }

    #[test]
    fn handle_hover_nasm_it_provides_directive_info_2() {
        test_hover(
            "%def<cursor>ine",
            "%define [nasm]
Define Single-line macros that is resolved at the time the embedded macro is expanded.",
            &nasm_test_config(),
        );
    }
    #[test]
    fn handle_hover_nasm_it_provides_directive_info_3() {
        test_hover(
            ".ATT_<cursor>SYNTAX",
            ".att_syntax [nasm]
switch to AT&amp;T syntax",
            &nasm_test_config(),
        );
    }

    /**************************************************************************
     * Serialization Tests
     *************************************************************************/
    macro_rules! serialized_registers_test {
        ($serialized_path:literal, $raw_path:literal, $populate_fn:expr) => {
            let mut cmp_map = HashMap::new();
            let regs_ser = include_bytes!($serialized_path);
            let ser_vec =
                bincode::borrow_decode_from_slice::<Vec<Register>, _>(regs_ser, BINCODE_CFG)
                    .unwrap()
                    .0;

            let regs_raw = include_str!($raw_path);
            let mut raw_vec = $populate_fn(regs_raw).unwrap();

            // HACK: Windows line endings...
            if cfg!(target_os = "windows") {
                for reg in &mut raw_vec {
                    if let Some(descr) = &reg.description {
                        reg.description = Some(descr.replace('\r', ""));
                    }
                }
            }

            for reg in ser_vec {
                *cmp_map.entry(reg.clone()).or_insert(0) += 1;
            }
            for reg in raw_vec {
                let entry = cmp_map.get_mut(&reg).unwrap();
                assert!(
                    *entry != 0,
                    "Expected at least one more instruction entry for {reg:?}, but the count is 0"
                );
                *entry -= 1;
            }
            for (reg, count) in &cmp_map {
                assert!(
                    *count == 0,
                    "Expected count to be 0, found {count} for {reg:?}"
                );
            }
        };
    }
    #[test]
    fn serialized_x86_registers_are_up_to_date() {
        serialized_registers_test!(
            "serialized/registers/x86",
            "../docs_store/registers/x86.xml",
            populate_registers
        );
    }
    #[test]
    fn serialized_x86_64_registers_are_up_to_date() {
        serialized_registers_test!(
            "serialized/registers/x86_64",
            "../docs_store/registers/x86_64.xml",
            populate_registers
        );
    }
    #[test]
    fn serialized_arm_registers_are_valid() {
        let ser = include_bytes!("serialized/registers/arm");
        let regs = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(regs.len() > 300, "Expected 300+ ARM32 registers/SysRegs, got {}", regs.len());
        assert!(regs.iter().all(|r| r.arch == Arch::ARM));
        let names: HashSet<&str> = regs.iter().map(|r| r.name.as_str()).collect();
        for expected in ["r0", "sp", "lr", "pc", "cpsr", "sctlr", "vbar", "ttbr0"] {
            assert!(names.contains(expected), "Missing ARM32 register/SysReg `{expected}`");
        }
    }
    #[test]
    fn serialized_arm64_registers_are_valid() {
        let ser = include_bytes!("serialized/registers/arm64");
        let regs = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(regs.len() > 900, "Expected 900+ ARM64 registers/SysRegs, got {}", regs.len());
        assert!(regs.iter().all(|r| r.arch == Arch::ARM64));
        let names: HashSet<&str> = regs.iter().map(|r| r.name.as_str()).collect();
        for expected in ["x0", "w0", "sp", "lr", "v0", "z0", "p0", "sctlr_el1", "vbar_el1", "elr_el1", "esr_el1", "ttbr0_el1", "nzcv", "daif"] {
            assert!(names.contains(expected), "Missing ARM64 register/SysReg `{expected}`");
        }
    }
    #[test]
    fn serialized_riscv_registers_are_valid() {
        let ser = include_bytes!("serialized/registers/riscv");
        let regs = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(regs.len() > 500, "Expected 500+ RISC-V registers/CSRs, got {}", regs.len());
        assert!(regs.iter().all(|r| r.arch == Arch::RISCV));
        let names: HashSet<&str> = regs.iter().map(|r| r.name.as_str()).collect();
        for expected in ["x0", "a0", "sp", "ra", "fp", "f0", "v0", "mtvec", "mstatus", "mcause", "satp"] {
            assert!(names.contains(expected), "Missing RISC-V register/CSR `{expected}`");
        }
    }
    #[test]
    fn serialized_avr_registers_are_up_to_date() {
        serialized_registers_test!(
            "serialized/registers/avr",
            "../docs_store/registers/avr.xml",
            populate_registers
        );
    }

    macro_rules! serialized_instructions_test {
        ($serialized_path:literal, $raw_path:literal, $populate_fn:expr) => {
            let mut cmp_map = HashMap::new();
            let instrs_ser = include_bytes!($serialized_path);
            let mut ser_vec =
                bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(instrs_ser, BINCODE_CFG)
                    .unwrap()
                    .0;
            let instrs_raw = include_str!($raw_path);
            let mut raw_vec = $populate_fn(instrs_raw).unwrap();

            // HACK: Windows line endings...
            if cfg!(target_os = "windows") {
                for instr in &mut raw_vec {
                    instr.summary = instr.summary.replace('\r', "");
                    for form in &mut instr.forms {
                        if let Some(descr) = &form.avr_summary {
                            form.avr_summary = Some(descr.replace('\r', ""));
                        }
                    }
                }
            }

            // HACK: To work around the difference in extra info urls between testing
            // and production
            for instr in &mut ser_vec {
                instr.url = None;
            }
            for instr in &mut raw_vec {
                instr.url = None;
            }

            for instr in ser_vec {
                *cmp_map.entry(instr.clone()).or_insert(0) += 1;
            }
            for instr in raw_vec {
                let entry = cmp_map.get_mut(&instr).unwrap();
                assert!(
                    *entry != 0,
                    "Expected at least one more instruction entry for {instr:?}, but the count is 0"
                );
                *entry -= 1;
            }
            for (instr, count) in &cmp_map {
                assert!(
                    *count == 0,
                    "Expected count to be 0, found {count} for {instr:?}"
                );
            }
        };
    }

    #[test]
    fn serialized_x86_and_x86_64_instructions_are_valid() {
        let x86_ser = include_bytes!("serialized/opcodes/x86");
        let x86 = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(x86_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(
            x86.len() > 1200,
            "Expected 1200+ official Intel SDM x86 instructions, got {}",
            x86.len()
        );
        assert!(x86.iter().all(|i| i.arch == Arch::X86));
        assert!(x86.iter().all(|i| i.isa.is_some()));
        let x86_names: HashSet<&str> = x86.iter().map(|i| i.name.as_str()).collect();
        for expected in ["add", "mov", "push", "pop", "call", "ret", "je", "jne", "cmove", "aaa", "nop", "movlps", "addpd", "vaddpd"] {
            assert!(x86_names.contains(expected), "Missing x86 instruction `{expected}`");
        }
        assert!(!x86_names.contains("syscall"), "`syscall` should be 64-bit only");

        let x64_ser = include_bytes!("serialized/opcodes/x86_64");
        let x64 = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(x64_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(
            x64.len() > 1300,
            "Expected 1300+ official Intel SDM x86-64 instructions, got {}",
            x64.len()
        );
        assert!(x64.iter().all(|i| i.arch == Arch::X86_64));
        assert!(x64.iter().all(|i| i.isa.is_some()));
        let x64_names: HashSet<&str> = x64.iter().map(|i| i.name.as_str()).collect();
        for expected in ["add", "mov", "push", "pop", "call", "ret", "je", "jne", "cmove", "syscall", "nop", "movlps", "addpd", "vaddpd", "crc32", "tilerelease", "vpermilps"] {
            assert!(x64_names.contains(expected), "Missing x86-64 instruction `{expected}`");
        }
        assert!(!x64_names.contains("aaa"), "`aaa` should be 32-bit/legacy only");
    }
    #[test]
    fn serialized_avr_instructions_are_up_to_date() {
        serialized_instructions_test!(
            "serialized/opcodes/avr",
            "../docs_store/opcodes/avr.xml",
            populate_avr_instructions
        );
    }
    #[test]
    fn serialized_arm_and_arm64_instructions_are_valid() {
        let arm32_ser = include_bytes!("serialized/opcodes/arm");
        let arm32 = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(arm32_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(arm32.len() > 400, "Expected 400+ official AArch32 instructions, got {}", arm32.len());
        assert!(arm32.iter().all(|i| i.arch == Arch::ARM));
        let arm32_names: HashSet<&str> = arm32.iter().map(|i| i.name.as_str()).collect();
        for expected in ["add", "adds", "sub", "mov", "ldr", "str", "b", "bl", "bx", "push", "pop", "svc"] {
            assert!(arm32_names.contains(expected), "Missing official AArch32 instruction `{expected}`");
        }

        let arm64_ser = include_bytes!("serialized/opcodes/arm64");
        let arm64 = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(arm64_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(arm64.len() > 1500, "Expected 1500+ official A64 instructions, got {}", arm64.len());
        assert!(arm64.iter().all(|i| i.arch == Arch::ARM64));
        let arm64_names: HashSet<&str> = arm64.iter().map(|i| i.name.as_str()).collect();
        for expected in ["add", "sub", "mov", "adrp", "cbz", "ldp", "stp", "mrs", "msr", "ret", "b", "svc"] {
            assert!(arm64_names.contains(expected), "Missing official A64 instruction `{expected}`");
        }
    }

    #[test]
    fn serialized_riscv_instructions_are_valid() {
        let riscv_ser = include_bytes!("serialized/opcodes/riscv");
        let riscv = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(riscv_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(riscv.len() > 1400, "Expected 1400+ official RISC-V instructions, got {}", riscv.len());
        assert!(riscv.iter().all(|i| i.arch == Arch::RISCV));
        let names: HashSet<&str> = riscv.iter().map(|i| i.name.as_str()).collect();
        for expected in ["addi", "csrrw", "csrw", "csrr", "clz", "sh1add", "bset", "czero.eqz", "cbo.flush", "fence.i", "ret"] {
            assert!(names.contains(expected), "Missing official RISC-V instruction `{expected}`");
        }
    }

    #[test]
    fn handle_hover_arm32_and_arm64_official_docs() {
        let mut store = ServerStore::default();
        Arch::ARM.setup_instructions(&mut store.names_to_info.instructions);
        Arch::ARM.setup_registers(&mut store.names_to_info.registers);
        Arch::ARM64.setup_instructions(&mut store.names_to_info.instructions);
        Arch::ARM64.setup_registers(&mut store.names_to_info.registers);

        let hover_text = |arch: Arch, lang: &str, src: &str, col: u32| -> String {
            let cfg = Config {
                version: None,
                assembler: Assembler::Gas,
                instruction_set: arch,
                opts: Some(ConfigOptions::default()),
            };
            let uri = Uri::from_str("file:///arm_official_hover.s").unwrap();
            let mut doc_store = DocumentStore::new();
            crate::handle::handle_did_open_text_document_notification(
                &DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri: uri.clone(),
                        language_id: lang.to_string(),
                        version: 0,
                        text: src.to_string(),
                    },
                },
                &mut doc_store,
            );
            let params = HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line: 0, character: col },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            };
            let doc = doc_store.text_store.get_document(&uri).unwrap();
            let (word, offset) = crate::get_word_from_pos_params(doc, &params.text_document_position_params);
            let word = word.to_string();
            let hover = crate::get_hover_resp(&params, &cfg, &word, offset, &mut doc_store, &store)
                .unwrap_or_else(|| panic!("Expected hover for `{word}` ({arch}) in `{src}`"));
            match hover.contents {
                HoverContents::Markup(m) => m.value,
                other => panic!("Expected Markup hover, got {other:?}"),
            }
        };

        // Official AArch32 instructions + conditional suffix fallback
        let push_doc = hover_text(Arch::ARM, "arm", "    push {r4, lr}\n", 5);
        assert!(push_doc.contains("push [arm]"), "Got:\n{push_doc}");
        let beq_doc = hover_text(Arch::ARM, "arm", "    beq done\n", 5);
        assert!(beq_doc.contains("b [arm]"), "Got:\n{beq_doc}");
        let movne_doc = hover_text(Arch::ARM, "arm", "    movne r0, #1\n", 5);
        assert!(movne_doc.contains("mov [arm]"), "Got:\n{movne_doc}");

        // Official A64 instructions + b.<cond> fallback + official SysRegs
        let adrp_doc = hover_text(Arch::ARM64, "arm64", "    adrp x0, sym\n", 5);
        assert!(adrp_doc.contains("adrp [arm64]"), "Got:\n{adrp_doc}");
        let beq64_doc = hover_text(Arch::ARM64, "arm64", "    b.eq done\n", 6);
        assert!(beq64_doc.contains("b [arm64]") && beq64_doc.contains("B.<cond>"), "Got:\n{beq64_doc}");
        let mrs_doc = hover_text(Arch::ARM64, "arm64", "    mrs x0, sctlr_el1\n", 5);
        assert!(mrs_doc.contains("mrs [arm64]"), "Got:\n{mrs_doc}");
        let sctlr64_doc = hover_text(Arch::ARM64, "arm64", "    mrs x0, sctlr_el1\n", 14);
        assert!(
            sctlr64_doc.contains("SCTLR_EL1 [arm64]") && sctlr64_doc.contains("System Control Register"),
            "Got:\n{sctlr64_doc}"
        );
        let sctlr32_doc = hover_text(Arch::ARM, "arm", "    mrc p15, 0, r0, sctlr\n", 22);
        assert!(
            sctlr32_doc.contains("SCTLR [arm]") && sctlr32_doc.contains("System Control Register"),
            "Got:\n{sctlr32_doc}"
        );
    }

    macro_rules! serialized_directives_test {
        ($serialized_path:literal, $raw_path:literal, $populate_fn:expr) => {
            let mut cmp_map = HashMap::new();
            let dirs_ser = include_bytes!($serialized_path);
            let ser_vec =
                bincode::borrow_decode_from_slice::<Vec<Directive>, _>(dirs_ser, BINCODE_CFG)
                    .unwrap()
                    .0;

            let dirs_raw = include_str!($raw_path);
            let mut raw_vec = $populate_fn(dirs_raw).unwrap();

            // HACK: Windows line endings...
            if cfg!(target_os = "windows") {
                for dir in &mut raw_vec {
                    dir.description = dir.description.replace('\r', "");
                }
            }

            for dir in ser_vec {
                *cmp_map.entry(dir.clone()).or_insert(0) += 1;
            }
            for dir in raw_vec {
                let entry = cmp_map.get_mut(&dir).unwrap();
                assert!(
                    *entry != 0,
                    "Expected at least one more instruction entry for {dir:?}, but the count is 0"
                );
                *entry -= 1;
            }
            for (dir, count) in &cmp_map {
                assert!(
                    *count == 0,
                    "Expected count to be 0, found {count} for {dir:?}"
                );
            }
        };
    }
    #[test]
    fn serialized_gas_directives_are_valid() {
        let gas_ser = include_bytes!("serialized/directives/gas");
        let gas = bincode::borrow_decode_from_slice::<Vec<Directive>, _>(gas_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert!(
            gas.len() > 200,
            "Expected 200+ official binutils-gdb GAS directives, got {}",
            gas.len()
        );
        assert!(gas.iter().all(|d| d.assembler == Assembler::Gas));
        let names: HashSet<&str> = gas.iter().map(|d| d.name.as_str()).collect();
        for expected in [
            ".incbin",
            ".include",
            ".text",
            ".data",
            ".bss",
            ".section",
            ".globl",
            ".global",
            ".align",
            ".balign",
            ".balignw",
            ".balignl",
            ".p2align",
            ".2byte",
            ".4byte",
            ".8byte",
            ".byte",
            ".word",
            ".long",
            ".quad",
            ".ascii",
            ".asciz",
            ".string",
            ".zero",
            ".space",
            ".if",
            ".ifdef",
            ".ifndef",
            ".macro",
            ".endm",
            ".cfi_startproc",
            ".cfi_endproc",
            ".option",
            ".insn",
            ".attribute",
            ".code16",
            ".code32",
            ".code64",
            ".intel_syntax",
            ".att_syntax",
            ".thumb",
            ".thumb_func",
            ".abort",
        ] {
            assert!(names.contains(expected), "Missing GAS directive `{expected}`");
        }
        // Verify deprecated directives and clean Texinfo-to-Markdown conversion
        let abort = gas.iter().find(|d| d.name == ".abort").unwrap();
        assert!(abort.deprecated, "Expected `.abort` to be marked deprecated");
        for d in &gas {
            assert!(
                !d.description.contains("@code{") && !d.description.contains("@var{"),
                "Unparsed Texinfo markup left in {}: {}",
                d.name,
                d.description
            );
        }
    }
    #[test]
    fn serialized_masm_directives_are_up_to_date() {
        serialized_directives_test!(
            "serialized/directives/masm",
            "../docs_store/directives/masm.xml",
            populate_masm_nasm_fasm_directives
        );
    }
    #[test]
    fn serialized_nasm_directives_are_up_to_date() {
        serialized_directives_test!(
            "serialized/directives/nasm",
            "../docs_store/directives/nasm.xml",
            populate_masm_nasm_fasm_directives
        );
    }
    #[test]
    fn serialized_avr_directives_are_up_to_date() {
        serialized_directives_test!(
            "serialized/directives/avr",
            "../docs_store/directives/avr.xml",
            populate_avr_directives
        );
    }
    #[test]
    fn serialized_fasm_directives_are_up_to_date() {
        serialized_directives_test!(
            "serialized/directives/fasm",
            "../docs_store/directives/fasm.xml",
            populate_masm_nasm_fasm_directives
        );
    }

    #[test]
    fn send_empty_resp_returns_null_without_error() {
        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let req_id = lsp_server::RequestId::from(1);

        crate::send_empty_resp(&server_conn, req_id.clone()).unwrap();

        let msg = client_conn.receiver.recv().unwrap();
        match msg {
            lsp_server::Message::Response(resp) => {
                assert_eq!(resp.id, req_id);
                assert_eq!(resp.result, Some(serde_json::Value::Null));
                assert!(resp.error.is_none());

                let serialized = serde_json::to_value(&resp).unwrap();
                assert!(serialized.get("result").is_some_and(serde_json::Value::is_null));
                assert!(serialized.get("error").is_none());
            }
            other => panic!("Expected response message, got {other:?}"),
        }
    }

    #[test]
    fn handle_hover_unknown_symbol_returns_null_without_error() {
        let config = riscv_test_config();
        let info = init_global_info(&config).expect("Failed to load info");
        let store = init_test_store(&info);
        let uri: Uri = Uri::from_str("file:///test.s").unwrap();

        let mut doc_store = DocumentStore::new();
        let did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: "    unknown_symbol_xyz\n".to_string(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open_params, &mut doc_store);

        let hover_params = HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position {
                    line: 0,
                    character: 6,
                },
            },
            work_done_progress_params: WorkDoneProgressParams {
                work_done_token: None,
            },
        };

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let req_id = lsp_server::RequestId::from(42);
        crate::handle::handle_hover_request(
            &server_conn,
            req_id.clone(),
            &config,
            &hover_params,
            &mut doc_store,
            &store,
        )
        .unwrap();

        let msg = client_conn.receiver.recv().unwrap();
        match msg {
            lsp_server::Message::Response(resp) => {
                assert_eq!(resp.id, req_id);
                assert_eq!(resp.result, Some(serde_json::Value::Null));
                assert!(resp.error.is_none());
            }
            other => panic!("Expected response message, got {other:?}"),
        }
    }

    #[test]
    fn handle_hover_utf8_and_arm64_dot_label_do_not_panic() {
        let arm64_config = Config {
            version: None,
            assembler: Assembler::None,
            instruction_set: Arch::ARM64,
            opts: Some(ConfigOptions::default()),
        };
        let info = init_global_info(&arm64_config).expect("Failed to load info");
        let store = init_test_store(&info);
        let uri: Uri = Uri::from_str("file:///arm64_utf8.s").unwrap();

        let mut doc_store = DocumentStore::new();
        let did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: "    b .Ldone // 中文注释\n".to_string(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open_params, &mut doc_store);

        // Hover over `.Ldone` (after the dot), over Chinese characters, and past end of line
        for (req_num, col) in [(1, 8), (2, 18), (3, 100)] {
            let hover_params = HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position {
                        line: 0,
                        character: col,
                    },
                },
                work_done_progress_params: WorkDoneProgressParams {
                    work_done_token: None,
                },
            };

            let (server_conn, client_conn) = lsp_server::Connection::memory();
            let req_id = lsp_server::RequestId::from(req_num);
            crate::handle::handle_hover_request(
                &server_conn,
                req_id.clone(),
                &arm64_config,
                &hover_params,
                &mut doc_store,
                &store,
            )
            .unwrap();

            let msg = client_conn.receiver.recv().unwrap();
            match msg {
                lsp_server::Message::Response(resp) => {
                    assert_eq!(resp.id, req_id);
                    assert_eq!(resp.result, Some(serde_json::Value::Null));
                    assert!(resp.error.is_none());
                }
                other => panic!("Expected response message, got {other:?}"),
            }
        }
    }

    #[test]
    fn infer_config_from_compile_commands_and_flags() {
        use compile_commands::{CompileArgs, CompileCommand, SourceFile};

        let cases = [
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("boot.S")),
                    arguments: Some(CompileArgs::Arguments(vec![
                        "riscv64-unknown-elf-gcc".into(),
                        "-march=rv64gc".into(),
                        "-c".into(),
                        "boot.S".into(),
                    ])),
                    command: None,
                    output: None,
                },
                (Some(Arch::RISCV), Some(Assembler::Gas)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("head.S")),
                    arguments: None,
                    command: Some("aarch64-linux-gnu-gcc -c head.S".into()),
                    output: None,
                },
                (Some(Arch::ARM64), Some(Assembler::Gas)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("startup.s")),
                    arguments: None,
                    command: Some("arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -c startup.s".into()),
                    output: None,
                },
                (Some(Arch::ARM), Some(Assembler::Gas)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("main.s")),
                    arguments: None,
                    command: Some("clang --target=riscv32-unknown-elf -c main.s".into()),
                    output: None,
                },
                (Some(Arch::RISCV), Some(Assembler::Gas)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("main.asm")),
                    arguments: None,
                    command: Some("nasm -f elf64 main.asm".into()),
                    output: None,
                },
                (Some(Arch::X86_64), Some(Assembler::Nasm)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::File(PathBuf::from("legacy.s")),
                    arguments: None,
                    command: Some("ccache x86_64-linux-gnu-gcc -m32 -c legacy.s".into()),
                    output: None,
                },
                (Some(Arch::X86), Some(Assembler::Gas)),
            ),
            (
                CompileCommand {
                    directory: PathBuf::from("/proj"),
                    file: SourceFile::All,
                    arguments: Some(CompileArgs::Flags(vec![
                        "--target=aarch64-linux-gnu".into(),
                    ])),
                    command: None,
                    output: None,
                },
                (Some(Arch::ARM64), None),
            ),
        ];

        for (cmd, expected) in cases {
            assert_eq!(crate::infer_config_from_compile_cmd(&cmd), expected);
        }
    }

    #[test]
    fn resolve_config_respects_three_tier_priority() {
        use compile_commands::{CompileArgs, CompileCommand, SourceFile};

        let uri: Uri = Uri::from_str("file:///workspace/boot.S").unwrap();
        let cc_riscv = vec![CompileCommand {
            directory: PathBuf::from("/workspace"),
            file: SourceFile::File(PathBuf::from("boot.S")),
            arguments: Some(CompileArgs::Arguments(vec![
                "riscv64-unknown-elf-gcc".into(),
                "-c".into(),
                "boot.S".into(),
            ])),
            command: None,
            output: None,
        }];

        // Priority 1a: explicit [[project]] matching an existing directory beats language mode & compile_commands
        let samples_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("samples")
            .canonicalize()
            .unwrap();
        let sample_file = samples_dir.join("riscv.s");
        let sample_uri = Uri::from_str(&format!("file://{}", sample_file.display())).unwrap();
        let root_with_project = crate::RootConfig {
            default_config: Some(Config::default()),
            projects: Some(vec![crate::ProjectConfig {
                path: samples_dir,
                config: Config {
                    version: None,
                    assembler: Assembler::Gas,
                    instruction_set: Arch::ARM64,
                    opts: Some(ConfigOptions::default()),
                },
            }]),
            has_explicit_default_config: false,
        };
        let resolved =
            crate::resolve_config(&root_with_project, &sample_uri, Some("x86"), &cc_riscv);
        assert_eq!(resolved.config.instruction_set, Arch::ARM64);
        assert_eq!(resolved.source, crate::ConfigSource::ProjectConfig);

        // Priority 1b: explicit [default_config] beats language mode and compile_commands
        let explicit_default = crate::RootConfig {
            default_config: Some(Config {
                version: None,
                assembler: Assembler::Gas,
                instruction_set: Arch::ARM64,
                opts: Some(ConfigOptions::default()),
            }),
            projects: None,
            has_explicit_default_config: true,
        };
        let resolved = crate::resolve_config(&explicit_default, &uri, Some("x86"), &cc_riscv);
        assert_eq!(resolved.config.instruction_set, Arch::ARM64);
        assert_eq!(resolved.source, crate::ConfigSource::DefaultConfig);

        // Priority 2: VS Code language mode beats compile_commands when no explicit config
        let auto_root = crate::RootConfig::default();
        let resolved = crate::resolve_config(&auto_root, &uri, Some("arm64"), &cc_riscv);
        assert_eq!(resolved.config.instruction_set, Arch::ARM64);
        assert_eq!(resolved.source, crate::ConfigSource::LanguageMode);

        // Priority 3: compile_commands applies when language mode is generic "asm"
        let resolved = crate::resolve_config(&auto_root, &uri, Some("asm"), &cc_riscv);
        assert_eq!(resolved.config.instruction_set, Arch::RISCV);
        assert_eq!(resolved.config.assembler, Assembler::Gas);
        assert_eq!(resolved.source, crate::ConfigSource::CompileCommands);

        // Unlisted file in a unanimous compile_commands.json workspace inherits the arch
        let other_uri: Uri = Uri::from_str("file:///workspace/other.inc").unwrap();
        let resolved = crate::resolve_config(&auto_root, &other_uri, Some("asm"), &cc_riscv);
        assert_eq!(resolved.config.instruction_set, Arch::RISCV);
        assert_eq!(resolved.source, crate::ConfigSource::CompileCommands);

        // Conflicting arches in compile_commands.json do not guess for unlisted files
        let mut mixed_cc = cc_riscv;
        mixed_cc.push(CompileCommand {
            directory: PathBuf::from("/workspace"),
            file: SourceFile::File(PathBuf::from("arm.S")),
            arguments: None,
            command: Some("aarch64-linux-gnu-gcc -c arm.S".into()),
            output: None,
        });
        let resolved = crate::resolve_config(&auto_root, &other_uri, Some("asm"), &mixed_cc);
        assert_eq!(resolved.source, crate::ConfigSource::Fallback);
    }

    #[test]
    fn active_config_request_and_arm64_register_loading() {
        let mut store = ServerStore::default();
        Arch::RISCV.setup_instructions(&mut store.names_to_info.instructions);
        Arch::RISCV.setup_registers(&mut store.names_to_info.registers);
        Arch::ARM64.setup_instructions(&mut store.names_to_info.instructions);
        Arch::ARM64.setup_registers(&mut store.names_to_info.registers);

        // Verify ARM64 registers (e.g. x0) are actually loaded
        assert!(
            store
                .names_to_info
                .registers
                .contains_key(&(Arch::ARM64, "x0".to_string()))
        );

        let root_config = crate::RootConfig::default();
        let uri: Uri = Uri::from_str("file:///test_switch.s").unwrap();
        let mut doc_store = DocumentStore::new();
        let did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "arm64".to_string(),
                version: 0,
                text: "    mov x0, #1\n".to_string(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open_params, &mut doc_store);

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let req = lsp_server::Request {
            id: lsp_server::RequestId::from(7),
            method: "asm-lsp/activeConfig".to_string(),
            params: serde_json::json!({ "uri": uri.as_str() }),
        };
        crate::handle::handle_request(req, &server_conn, &root_config, &mut doc_store, &store)
            .unwrap();

        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                let val = resp.result.expect("Expected result");
                assert_eq!(val["arch"], "arm64");
                assert_eq!(val["assembler"], "gas");
                assert_eq!(val["source"], "language_mode");
            }
            other => panic!("Expected response, got {other:?}"),
        }
    }

    #[test]
    fn document_diagnostic_request_responds_and_switches_with_architecture() {
        let samples_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("samples")
            .canonicalize()
            .unwrap();
        let riscv_file = samples_dir.join("riscv.s");
        let riscv_uri = Uri::from_str(&format!("file://{}", riscv_file.display())).unwrap();
        let riscv_text = std::fs::read_to_string(&riscv_file).unwrap();

        let root_config = crate::RootConfig::default();
        let store = ServerStore {
            client_supports_pull_diagnostics: true,
            ..Default::default()
        };
        let mut doc_store = DocumentStore::new();

        // 1. Open samples/riscv.s as x86 -> pull diagnostics returns proper full report
        let open_x86 = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: riscv_uri.clone(),
                language_id: "x86".to_string(),
                version: 0,
                text: riscv_text.clone(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&open_x86, &mut doc_store);

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let req_x86 = lsp_server::Request {
            id: lsp_server::RequestId::from(10),
            method: "textDocument/diagnostic".to_string(),
            params: serde_json::json!({
                "textDocument": { "uri": riscv_uri.as_str() }
            }),
        };
        crate::handle::handle_request(req_x86, &server_conn, &root_config, &mut doc_store, &store)
            .unwrap();

        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                assert_eq!(resp.id, lsp_server::RequestId::from(10));
                assert!(resp.error.is_none());
                let val = resp.result.expect("Expected full diagnostic report");
                assert_eq!(val["kind"], "full");
                assert!(val["items"].is_array());
            }
            other => panic!("Expected diagnostic Response (not notification), got {other:?}"),
        }

        // 2. Switch language mode to riscv (didClose + didOpen) -> diagnostics re-run with RISC-V compiler
        let close_notif = lsp_types::DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: riscv_uri.clone(),
            },
        };
        crate::handle::handle_did_close_text_document_notification(&close_notif, &mut doc_store);
        let open_riscv = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: riscv_uri.clone(),
                language_id: "riscv".to_string(),
                version: 1,
                text: riscv_text,
            },
        };
        crate::handle::handle_did_open_text_document_notification(&open_riscv, &mut doc_store);

        let req_riscv = lsp_server::Request {
            id: lsp_server::RequestId::from(11),
            method: "textDocument/diagnostic".to_string(),
            params: serde_json::json!({
                "textDocument": { "uri": riscv_uri.as_str() }
            }),
        };
        crate::handle::handle_request(
            req_riscv,
            &server_conn,
            &root_config,
            &mut doc_store,
            &store,
        )
        .unwrap();

        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                assert_eq!(resp.id, lsp_server::RequestId::from(11));
                assert!(resp.error.is_none());
                let val = resp.result.expect("Expected full diagnostic report");
                assert_eq!(val["kind"], "full");
                assert_eq!(
                    val["items"].as_array().unwrap().len(),
                    0,
                    "Expected zero diagnostics for valid samples/riscv.s under riscv mode, got: {val}"
                );
            }
            other => panic!("Expected diagnostic Response, got {other:?}"),
        }
    }

    #[test]
    fn default_compilers_match_target_architecture() {
        let rv_cfg = riscv_test_config();
        let rv_compilers = crate::default_compilers_for_config(&rv_cfg);
        assert!(
            rv_compilers
                .iter()
                .any(|(c, _, _)| *c == "riscv64-linux-gnu-gcc")
        );
        if !cfg!(any(target_arch = "riscv64", target_arch = "riscv32")) {
            assert!(!rv_compilers.iter().any(|(c, _, _)| *c == "gcc"));
        }

        let arm_cfg = arm_test_config();
        let arm_compilers = crate::default_compilers_for_config(&arm_cfg);
        assert!(
            arm_compilers
                .iter()
                .any(|(c, _, _)| *c == "arm-none-eabi-gcc")
        );
        if !cfg!(target_arch = "arm") {
            assert!(!arm_compilers.iter().any(|(c, _, _)| *c == "gcc"));
        }
    }

    #[test]
    fn nested_subproject_compile_commands_and_ysyx_entry_are_detected() {
        let tmp_root = std::env::temp_dir().join(format!(
            "asm_lsp_nested_cc_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);

        let am_dir = tmp_root.join("abstract-machine").join("am");
        let trap_dir = am_dir.join("src").join("riscv").join("nemu");
        std::fs::create_dir_all(&trap_dir).unwrap();

        let trap_file = trap_dir.join("trap.S");
        std::fs::write(&trap_file, ".globl _start\n_start:\n    addi a0, x0, 1\n    ecall\n")
            .unwrap();
        let trap_canon = trap_file.canonicalize().unwrap();
        let am_canon = am_dir.canonicalize().unwrap();
        let fake_out = am_canon
            .join("build")
            .join("riscv32-nemu")
            .join("src")
            .join("riscv")
            .join("nemu")
            .join("trap.o");

        // Mirrors the exact ysyx-workbench compile_commands.json structure, placed inside `am/`
        let cc_json = serde_json::json!([
            {
                "arguments": [
                    "/usr/bin/riscv64-linux-gnu-gcc",
                    format!("-I{}", am_canon.join("src").display()),
                    format!("-I{}", am_canon.join("include").display()),
                    "-fno-pic",
                    "-march=rv64g",
                    "-mcmodel=medany",
                    "-mstrict-align",
                    "-march=rv32im_zicsr",
                    "-mabi=ilp32",
                    "-O0",
                    "-c",
                    "-o",
                    fake_out.display().to_string(),
                    trap_canon.display().to_string()
                ],
                "directory": am_canon.display().to_string(),
                "file": trap_canon.display().to_string(),
                "output": fake_out.display().to_string()
            }
        ]);
        std::fs::write(
            am_canon.join("compile_commands.json"),
            serde_json::to_string_pretty(&cc_json).unwrap(),
        )
        .unwrap();

        let trap_uri = Uri::from_str(&format!("file://{}", trap_canon.display())).unwrap();
        let root_config = crate::RootConfig::default();
        // Notice `store.compile_commands` is EMPTY (simulating workspace opened at `ysyx-workbench/`)
        let store = ServerStore {
            client_supports_pull_diagnostics: true,
            ..Default::default()
        };
        let mut doc_store = DocumentStore::new();
        let did_open = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: trap_uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: std::fs::read_to_string(&trap_canon).unwrap(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open, &mut doc_store);

        let (server_conn, client_conn) = lsp_server::Connection::memory();

        // 1. activeConfig should detect RISC-V from `am/compile_commands.json`
        let req_cfg = lsp_server::Request {
            id: lsp_server::RequestId::from(100),
            method: "asm-lsp/activeConfig".to_string(),
            params: serde_json::json!({ "uri": trap_uri.as_str(), "languageId": "asm" }),
        };
        crate::handle::handle_request(req_cfg, &server_conn, &root_config, &mut doc_store, &store)
            .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                let val = resp.result.expect("Expected activeConfig response");
                assert_eq!(val["arch"], "riscv");
                assert_eq!(val["assembler"], "gas");
                assert_eq!(val["source"], "compile_commands");
            }
            other => panic!("Expected activeConfig response, got {other:?}"),
        }

        // 2. Pull diagnostics should succeed with 0 errors even though `build/riscv32-nemu/...` does NOT exist
        let req_diag = lsp_server::Request {
            id: lsp_server::RequestId::from(101),
            method: "textDocument/diagnostic".to_string(),
            params: serde_json::json!({ "textDocument": { "uri": trap_uri.as_str() } }),
        };
        crate::handle::handle_request(req_diag, &server_conn, &root_config, &mut doc_store, &store)
            .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                let val = resp.result.expect("Expected diagnostic report");
                assert_eq!(val["kind"], "full");
                assert_eq!(
                    val["items"].as_array().unwrap().len(),
                    0,
                    "Expected zero diagnostics for trap.S, got: {val}"
                );
            }
            other => panic!("Expected diagnostic response, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn live_unsaved_edits_update_diagnostics_immediately_default_compiler() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "asm_lsp_live_diag_default_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let src_file = tmp_dir.join("live.s");
        let valid_src = ".globl main\nmain:\n    nop\n    ret\n";
        std::fs::write(&src_file, valid_src).unwrap();
        let src_canon = src_file.canonicalize().unwrap();
        let uri = Uri::from_str(&format!("file://{}", src_canon.display())).unwrap();

        let root_config = crate::RootConfig::default();
        let store = ServerStore {
            client_supports_pull_diagnostics: true,
            ..Default::default()
        };
        let mut doc_store = DocumentStore::new();

        let did_open = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "x86".to_string(),
                version: 0,
                text: valid_src.to_string(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open, &mut doc_store);

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let pull_diag = |id: i32, doc_store: &mut DocumentStore| -> Vec<serde_json::Value> {
            let req = lsp_server::Request {
                id: lsp_server::RequestId::from(id),
                method: "textDocument/diagnostic".to_string(),
                params: serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
            };
            crate::handle::handle_request(req, &server_conn, &root_config, doc_store, &store)
                .unwrap();
            match client_conn.receiver.recv().unwrap() {
                lsp_server::Message::Response(resp) => {
                    assert!(resp.error.is_none());
                    let val = resp.result.expect("Expected diagnostic report");
                    assert_eq!(val["kind"], "full");
                    val["items"].as_array().unwrap().clone()
                }
                other => panic!("Expected diagnostic response, got {other:?}"),
            }
        };

        // 1. Valid file initially has 0 diagnostics
        let items = pull_diag(200, &mut doc_store);
        assert!(items.is_empty(), "Expected 0 diagnostics initially, got: {items:?}");

        // 2. Introduce an invalid instruction via didChange WITHOUT saving to disk
        let break_change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 1,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range {
                    start: Position { line: 2, character: 4 },
                    end: Position { line: 2, character: 7 },
                }),
                range_length: None,
                text: "totally_invalid_opcode".to_string(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&break_change, &mut doc_store)
            .unwrap();

        // Disk file is still valid, yet diagnostics must immediately report the unsaved error
        let items = pull_diag(201, &mut doc_store);
        assert!(
            !items.is_empty(),
            "Expected immediate diagnostics for unsaved edit without saving"
        );
        assert_eq!(items[0]["range"]["start"]["line"], 2);

        // 3. Fix the instruction via didChange WITHOUT saving to disk -> diagnostics clear immediately
        let fix_change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range {
                    start: Position { line: 2, character: 4 },
                    end: Position { line: 2, character: 26 },
                }),
                range_length: None,
                text: "nop".to_string(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&fix_change, &mut doc_store)
            .unwrap();

        let items = pull_diag(202, &mut doc_store);
        assert!(
            items.is_empty(),
            "Expected diagnostics to clear immediately on unsaved fix, got: {items:?}"
        );

        // 4. Full-document sync change (range: None) should also work safely without error
        let full_change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 3,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: ".globl main\nmain:\n    bogus_op\n".to_string(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&full_change, &mut doc_store)
            .unwrap();
        let items = pull_diag(203, &mut doc_store);
        assert!(!items.is_empty(), "Expected error after full-sync invalid edit");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn live_unsaved_edits_update_diagnostics_immediately_with_compile_commands() {
        if !std::path::Path::new("/usr/bin/riscv64-linux-gnu-gcc").exists() {
            return;
        }

        let tmp_root = std::env::temp_dir().join(format!(
            "asm_lsp_live_diag_cc_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);

        let am_dir = tmp_root.join("am");
        let trap_dir = am_dir.join("src").join("riscv").join("nemu");
        std::fs::create_dir_all(&trap_dir).unwrap();

        // Local header in same dir as trap.S to ensure `-I<orig_parent>` resolves `#include "..."`
        std::fs::write(trap_dir.join("local_defs.h"), "#define MY_IMM 42\n").unwrap();

        let trap_file = trap_dir.join("trap.S");
        let valid_src = "#include \"local_defs.h\"\n.globl _start\n_start:\n    addi a0, x0, MY_IMM\n    ecall\n";
        std::fs::write(&trap_file, valid_src).unwrap();
        let trap_canon = trap_file.canonicalize().unwrap();
        let am_canon = am_dir.canonicalize().unwrap();
        let fake_out = am_canon.join("build").join("trap.o");
        let fake_dep = am_canon.join("build").join("trap.d");

        let cc_json = serde_json::json!([
            {
                "arguments": [
                    "/usr/bin/riscv64-linux-gnu-gcc",
                    "-fno-pic",
                    "-march=rv32im_zicsr",
                    "-mabi=ilp32",
                    "-MMD",
                    "-MF",
                    fake_dep.display().to_string(),
                    "-c",
                    "-o",
                    fake_out.display().to_string(),
                    trap_canon.display().to_string()
                ],
                "directory": am_canon.display().to_string(),
                "file": trap_canon.display().to_string(),
                "output": fake_out.display().to_string()
            }
        ]);
        std::fs::write(
            am_canon.join("compile_commands.json"),
            serde_json::to_string_pretty(&cc_json).unwrap(),
        )
        .unwrap();

        let uri = Uri::from_str(&format!("file://{}", trap_canon.display())).unwrap();
        let root_config = crate::RootConfig::default();
        let store = ServerStore {
            client_supports_pull_diagnostics: true,
            ..Default::default()
        };
        let mut doc_store = DocumentStore::new();

        let did_open = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "asm".to_string(),
                version: 0,
                text: valid_src.to_string(),
            },
        };
        crate::handle::handle_did_open_text_document_notification(&did_open, &mut doc_store);

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let pull_diag = |id: i32, doc_store: &mut DocumentStore| -> Vec<serde_json::Value> {
            let req = lsp_server::Request {
                id: lsp_server::RequestId::from(id),
                method: "textDocument/diagnostic".to_string(),
                params: serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
            };
            crate::handle::handle_request(req, &server_conn, &root_config, doc_store, &store)
                .unwrap();
            match client_conn.receiver.recv().unwrap() {
                lsp_server::Message::Response(resp) => {
                    assert!(resp.error.is_none());
                    let val = resp.result.expect("Expected diagnostic report");
                    assert_eq!(val["kind"], "full");
                    val["items"].as_array().unwrap().clone()
                }
                other => panic!("Expected diagnostic response, got {other:?}"),
            }
        };

        // 1. Valid trap.S with local #include -> 0 diagnostics
        let items = pull_diag(300, &mut doc_store);
        assert!(items.is_empty(), "Expected 0 diagnostics initially, got: {items:?}");

        // 2. Break line 3 in memory WITHOUT saving to disk
        let break_change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 1,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range {
                    start: Position { line: 3, character: 4 },
                    end: Position { line: 3, character: 8 },
                }),
                range_length: None,
                text: "bad_rv_insn".to_string(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&break_change, &mut doc_store)
            .unwrap();

        let items = pull_diag(301, &mut doc_store);
        assert!(
            !items.is_empty(),
            "Expected immediate diagnostics for unsaved trap.S edit"
        );
        assert_eq!(items[0]["range"]["start"]["line"], 3);
        assert!(!fake_out.exists(), "Diagnostics must never create .o files");
        assert!(!fake_dep.exists(), "Diagnostics must never create .d files");

        // 3. Fix line 3 in memory WITHOUT saving to disk -> 0 diagnostics immediately
        let fix_change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range {
                    start: Position { line: 3, character: 4 },
                    end: Position { line: 3, character: 15 },
                }),
                range_length: None,
                text: "addi".to_string(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&fix_change, &mut doc_store)
            .unwrap();

        let items = pull_diag(302, &mut doc_store);
        assert!(
            items.is_empty(),
            "Expected diagnostics to clear immediately after unsaved fix, got: {items:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    fn complete_items(
        source: &str,
        config: &Config,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) -> Vec<lsp_types::CompletionItem> {
        let info = init_global_info(config).expect("Failed to load info");
        let globals = init_test_store(&info);
        let source_code = source.replace("<cursor>", "");

        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_asm::language()).unwrap();
        let tree = parser.parse(&source_code, None);
        let mut tree_entry = TreeEntry { tree, parser };

        let mut position: Option<Position> = None;
        for (line_num, line) in source.lines().enumerate() {
            if let Some((idx, _)) = line.match_indices("<cursor>").next() {
                position = Some(Position {
                    line: line_num as u32,
                    character: idx as u32,
                });
                break;
            }
        }

        let params = CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Uri::from_str("file:///test.S").unwrap(),
                },
                position: position.expect("No <cursor> marker found"),
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: Some(CompletionContext {
                trigger_kind,
                trigger_character,
            }),
        };

        get_comp_resp(
            &source_code,
            &mut tree_entry,
            &params,
            config,
            &globals.completion_items,
        )
        .map_or_default(|list| list.items)
    }

    #[test]
    fn handle_autocomplete_gas_incbin_and_directive_edge_cases() {
        let x64_gas = x86_x86_64_test_config();

        // 1. Bare `.` via trigger character and via manual invocation both suggest `.incbin`
        for (kind, ch) in [
            (CompletionTriggerKind::TRIGGER_CHARACTER, Some(".".to_string())),
            (CompletionTriggerKind::INVOKED, None),
        ] {
            let items = complete_items("    .<cursor>", &x64_gas, kind, ch);
            assert!(
                items.iter().any(|i| i.label == ".incbin"),
                "Expected `.incbin` after bare `.` ({kind:?}), got {} items",
                items.len()
            );
            assert!(items.iter().any(|i| i.label == ".text"));
            assert!(items.iter().any(|i| i.label == ".2byte"));
        }

        // 2. Partial `.inc` suggests `.incbin` and `.include` with non-duplicating text_edit
        let inc_items = complete_items(
            "    .inc<cursor>",
            &x64_gas,
            CompletionTriggerKind::INVOKED,
            None,
        );
        let incbin = inc_items
            .iter()
            .find(|i| i.label == ".incbin")
            .expect("Expected `.incbin` for `.inc`");
        assert!(inc_items.iter().any(|i| i.label == ".include"));
        match incbin.text_edit.as_ref().expect("Expected text_edit") {
            lsp_types::CompletionTextEdit::Edit(edit) => {
                assert_eq!(edit.new_text, ".incbin");
                assert_eq!(edit.range.start, Position { line: 0, character: 4 });
                assert_eq!(edit.range.end, Position { line: 0, character: 8 });
            }
            other @ lsp_types::CompletionTextEdit::InsertAndReplace(_) => {
                panic!("Unexpected text_edit: {other:?}")
            }
        }

        // 3. Mid-token completion with mixed string + numeric operands (tree-sitter-asm error node)
        let mid_items = complete_items(
            "    .inc<cursor>bin \"payload.bin\", 0, 16\n",
            &x64_gas,
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(mid_items.iter().any(|i| i.label == ".incbin"));

        // 4. Directive after a label, digit-prefixed `.2byte`, `.p2align`, uppercase `.INCB`
        for (src, expected) in [
            ("blob_start: .inc<cursor>", ".incbin"),
            ("    .2b<cursor>", ".2byte"),
            ("    .p2a<cursor>", ".p2align"),
            ("    .INCB<cursor>", ".incbin"),
        ] {
            let items = complete_items(src, &x64_gas, CompletionTriggerKind::INVOKED, None);
            assert!(
                items.iter().any(|i| i.label == expected),
                "Expected `{expected}` for `{src}`, got: {:?}",
                items.iter().map(|i| &i.label).take(10).collect::<Vec<_>>()
            );
        }

        // 5. NASM `%def` suggests `%define`
        let nasm_items = complete_items(
            "    %def<cursor>",
            &nasm_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(nasm_items.iter().any(|i| i.label == "%define"));

        // 6. RISC-V dotted instruction `fmv.<cursor>` must complete instructions, NOT directives
        let mut rv_gas = riscv_test_config();
        rv_gas.assembler = Assembler::Gas;
        let fmv_items = complete_items(
            "    fmv.<cursor>",
            &rv_gas,
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
        assert!(
            fmv_items.iter().any(|i| i.label == "fmv.w.x"),
            "Expected RISC-V `fmv.w.x`, got: {:?}",
            fmv_items.iter().map(|i| &i.label).take(10).collect::<Vec<_>>()
        );
        assert!(!fmv_items.iter().any(|i| i.label.starts_with('.')));

        // 7. Local label operand `jmp .L<cursor>` completes label `.Lloop`, NOT directives
        let lbl_items = complete_items(
            ".Lloop:\n    jmp .L<cursor>\n",
            &x64_gas,
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(lbl_items.iter().any(|i| i.label == ".Lloop"));
        assert!(!lbl_items.iter().any(|i| i.label == ".long"));

        // 8. GAS register `%r<cursor>` preserves `%` via text_edit starting after `%`
        let reg_items = complete_items(
            "    movq %r<cursor>",
            &x64_gas,
            CompletionTriggerKind::INVOKED,
            None,
        );
        let rax = reg_items
            .iter()
            .find(|i| i.label.eq_ignore_ascii_case("rax"))
            .expect("Expected `rax` register completion");
        match rax.text_edit.as_ref().expect("Expected register text_edit") {
            lsp_types::CompletionTextEdit::Edit(edit) => {
                // Line is `    movq %r`: `%` is at col 9, `r` is at col 10..11
                assert_eq!(edit.range.start, Position { line: 0, character: 10 });
                assert_eq!(edit.range.end, Position { line: 0, character: 11 });
            }
            other @ lsp_types::CompletionTextEdit::InsertAndReplace(_) => {
                panic!("Unexpected register text_edit: {other:?}")
            }
        }
    }

    #[test]
    fn completion_ordering_groups_by_isa_instead_of_alphabetical() {
        let rank_of = |items: &[lsp_types::CompletionItem], label: &str| -> usize {
            items
                .iter()
                .position(|i| i.label.eq_ignore_ascii_case(label))
                .unwrap_or_else(|| {
                    panic!(
                        "Expected `{label}` in completions (first 20: {:?})",
                        items.iter().map(|i| &i.label).take(20).collect::<Vec<_>>()
                    )
                })
        };

        // 1. x86-64: Base < MMX < SSE < SSE2
        let x64_items = complete_items(
            "    mov<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        let pos_mov = rank_of(&x64_items, "mov");
        let pos_movq = rank_of(&x64_items, "movq");
        let pos_movaps = rank_of(&x64_items, "movaps");
        let pos_movapd = rank_of(&x64_items, "movapd");
        assert!(pos_mov < pos_movq, "Expected mov ({pos_mov}) < movq ({pos_movq})");
        assert!(
            pos_movq < pos_movaps,
            "Expected movq/MMX ({pos_movq}) < movaps/SSE ({pos_movaps})"
        );
        assert!(
            pos_movaps < pos_movapd,
            "Expected movaps/SSE ({pos_movaps}) < movapd/SSE2 ({pos_movapd})"
        );
        // Verify sort_text is strictly non-decreasing and ISA labelDetails are present
        for win in x64_items.windows(2) {
            assert!(win[0].sort_text <= win[1].sort_text);
        }
        assert_eq!(
            x64_items[pos_mov]
                .label_details
                .as_ref()
                .and_then(|d| d.description.as_deref()),
            Some("Base")
        );

        let add_items = complete_items(
            "    add<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(rank_of(&add_items, "add") < rank_of(&add_items, "addps"));
        assert!(rank_of(&add_items, "addps") < rank_of(&add_items, "addpd"));
        assert!(rank_of(&add_items, "addpd") < rank_of(&add_items, "addsubpd"));

        // 2. RISC-V: Base I < M < A < Crypto/Z-ext
        let rv_a = complete_items(
            "    a<cursor>",
            &riscv_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        let pos_add = rank_of(&rv_a, "add");
        let pos_amoadd = rank_of(&rv_a, "amoadd.w");
        let pos_aes = rank_of(&rv_a, "aes32dsi");
        assert!(pos_add < pos_amoadd, "Expected add/I ({pos_add}) < amoadd.w/A ({pos_amoadd})");
        assert!(
            pos_amoadd < pos_aes,
            "Expected amoadd.w/A ({pos_amoadd}) < aes32dsi/Zknd ({pos_aes})"
        );

        let rv_m = complete_items(
            "    m<cursor>",
            &riscv_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(rank_of(&rv_m, "mv") < rank_of(&rv_m, "mul"));

        // 3. ARM64: A64 < NEON < SVE < SME
        let mut arm64_cfg = empty_test_config();
        arm64_cfg.instruction_set = Arch::ARM64;
        let arm64_items = complete_items(
            "    mov<cursor>",
            &arm64_cfg,
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(rank_of(&arm64_items, "mov") < rank_of(&arm64_items, "movi"));
        assert!(rank_of(&arm64_items, "movi") < rank_of(&arm64_items, "movprfx"));
        assert!(rank_of(&arm64_items, "movprfx") < rank_of(&arm64_items, "mova"));

        // 4. GAS directives: Core < CFI < Deprecated
        let gas_items = complete_items(
            "    .<cursor>",
            &gas_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
        assert!(rank_of(&gas_items, ".incbin") < rank_of(&gas_items, ".cfi_startproc"));
        assert!(rank_of(&gas_items, ".cfi_startproc") < rank_of(&gas_items, ".abort"));

        // 5. Registers: GPR < CSR/SysReg
        let rv_regs = complete_items(
            "    mv <cursor>",
            &riscv_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
        assert!(rank_of(&rv_regs, "a0") < rank_of(&rv_regs, "mstatus"));
    }

    #[test]
    fn hover_and_sig_help_for_intel_sdm_gas_texi_and_riscv_binutils() {
        // 1. Intel SDM hover + GAS AT&T mnemonic alias/suffix fallback + deduplication
        let x64_cfg = x86_x86_64_test_config();
        for (src, must_contain) in [
            ("    mov<cursor>l %eax, %ebx\n", &["mov [x86/x86-64]", "MOV.html"][..]),
            ("    lea<cursor>q (%rdi,%rsi,4), %rax\n", &["lea [x86/x86-64]", "LEA.html"][..]),
            ("    movzb<cursor>l (%rsi), %eax\n", &["movzx [x86/x86-64]", "MOVZX.html"][..]),
            ("    clt<cursor>d\n", &["cdq", "CWD-CDQ-CQO.html"][..]),
            ("    cqt<cursor>o\n", &["cqo", "CWD-CDQ-CQO.html"][..]),
            ("    crc3<cursor>2 %ebx, %eax\n", &["crc32", "CRC32.html", "SSE4.2"][..]),
            ("    no<cursor>p\n", &["nop", "No Operation"][..]),
            ("    vaddp<cursor>d %ymm0, %ymm1, %ymm2\n", &["vaddpd", "ADDPD.html", "AVX"][..]),
        ] {
            let md = hover_markdown(src, &x64_cfg);
            for needle in must_contain {
                assert!(
                    md.contains(needle),
                    "Expected `{needle}` in hover for `{src}`, got:\n{md}"
                );
            }
        }

        // Intel SDM signature help renders `asm_templates`
        let sig_src = "    add %eax, %ebx\n";
        let uri = Uri::from_str("file:///x86_sig.S").unwrap();
        let mut doc_store = DocumentStore::new();
        let mut store = ServerStore::default();
        Arch::X86.setup_instructions(&mut store.names_to_info.instructions);
        Arch::X86_64.setup_instructions(&mut store.names_to_info.instructions);
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "asm".to_string(),
                    version: 0,
                    text: sig_src.to_string(),
                },
            },
            &mut doc_store,
        );
        let sig_params = lsp_types::SignatureHelpParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 0, character: 9 },
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            context: None,
        };
        let tree_entry = doc_store.tree_store.get_mut(&uri).unwrap();
        let sig = crate::get_sig_help_resp(
            sig_src,
            &sig_params,
            &x64_cfg,
            tree_entry,
            &store.names_to_info.instructions,
        )
        .expect("Expected signature help for Intel SDM `add`");
        let sig_doc = format!("{:?}", sig.signatures[0].documentation);
        assert!(sig_doc.contains("ADD "), "Unexpected x86 sig doc: {sig_doc}");

        // 2. GNU binutils-gdb `.texi` GAS directives hover
        let gas_cfg = gas_test_config();
        for (src, must_contain) in [
            ("    .inc<cursor>bin \"data.bin\"\n", &[".incbin [gas]", "Incbin.html"][..]),
            ("    .opt<cursor>ion rvc\n", &[".option [gas]", "RISC-V"][..]),
            ("    .code<cursor>64\n", &[".code64 [gas]", "x86"][..]),
            ("    .intel_<cursor>syntax noprefix\n", &[".intel_syntax [gas]"][..]),
            ("    .ab<cursor>ort\n", &[".abort [gas]", "DEPRECATED"][..]),
        ] {
            let md = hover_markdown(src, &gas_cfg);
            for needle in must_contain {
                assert!(
                    md.contains(needle),
                    "Expected `{needle}` in GAS hover for `{src}`, got:\n{md}"
                );
            }
        }

        // 3. Official `riscv-asm-manual` RISC-V pseudoinstructions hover
        let rv_cfg = riscv_test_config();
        for (src, must_contain) in [
            ("    no<cursor>p\n", "addi x0, x0, 0"),
            ("    no<cursor>t a0, a1\n", "xori rd, rs, -1"),
            ("    ne<cursor>g a0, a1\n", "sub rd, x0, rs"),
            ("    seq<cursor>z a0, a1\n", "sltiu rd, rs, 1"),
            ("    sne<cursor>z a0, a1\n", "sltu rd, x0, rs"),
            ("    rdcy<cursor>cle a0\n", "csrrs rd, cycle, x0"),
            ("    fmv.<cursor>s fa0, fa1\n", "fsgnj.s frd, frs, frs"),
            ("    la<cursor> a0, sym\n", "auipc"),
            ("    cal<cursor>l foo\n", "auipc"),
            ("    uni<cursor>mp\n", "csrrw x0, cycle, x0"),
        ] {
            let md = hover_markdown(src, &rv_cfg);
            assert!(
                md.contains(must_contain),
                "Expected `{must_contain}` in RISC-V hover for `{src}`, got:\n{md}"
            );
        }
    }

    /// Decodes delta-encoded LSP `SemanticToken`s back into `(line, start_utf16, text, is_decl)`.
    fn decode_semantic_tokens(
        src: &str,
        tokens: &[lsp_types::SemanticToken],
    ) -> Vec<(u32, u32, String, bool)> {
        let lines: Vec<&str> = src.lines().collect();
        let mut out = Vec::with_capacity(tokens.len());
        let mut line = 0u32;
        let mut start = 0u32;
        for tok in tokens {
            line += tok.delta_line;
            if tok.delta_line == 0 {
                start += tok.delta_start;
            } else {
                start = tok.delta_start;
            }
            let line_str = lines[line as usize];
            let s_byte = crate::utf16_col_to_byte(line_str, start as usize);
            let e_byte = crate::utf16_col_to_byte(line_str, (start + tok.length) as usize);
            out.push((
                line,
                start,
                line_str[s_byte..e_byte].to_string(),
                (tok.token_modifiers_bitset & 1) != 0,
            ));
        }
        out
    }

    #[test]
    fn semantic_tokens_highlight_label_defs_and_refs_across_architectures() {
        // 1. RISC-V: globals, local `.L*`, numeric `1:`/`1f`/`1b`, relocations, external symbols,
        //    comments/strings excluded, registers excluded, UTF-8/Chinese UTF-16 column accuracy
        let mut rv_cfg = riscv_test_config();
        rv_cfg.assembler = Assembler::Gas;
        let rv_info = init_global_info(&rv_cfg).unwrap();
        let rv_store = init_test_store(&rv_info);
        let rv_src = "\
.global _start
.extern ext_table
/* 块注释 fake_in_block: _start */
/* 中文 */ _start: addi a0, x0, 1 // 行注释 fake: helloworld
    la a1, helloworld
    lui a2, %hi(helloworld)
    addi a2, a2, %lo(helloworld)
    la a3, ext_table
    call ext_fn
    j .Ldone
    bne a0, a1, 1f
1:
    bnez a0, 1b
    jr ra
.Ldone:
    ret
helloworld: .ascii \"_start: fake\"";
        let lsp_types::SemanticTokensResult::Tokens(rv_toks) =
            crate::get_semantic_tokens_resp(rv_src, &rv_cfg, &rv_store.names_to_info.registers)
        else {
            panic!("Expected full semantic tokens");
        };
        let decoded = decode_semantic_tokens(rv_src, &rv_toks.data);
        let expected: Vec<(u32, &str, bool)> = vec![
            (0, "_start", false),
            (1, "ext_table", false),
            (3, "_start", true),
            (4, "helloworld", false),
            (5, "helloworld", false),
            (6, "helloworld", false),
            (7, "ext_table", false),
            (8, "ext_fn", false),
            (9, ".Ldone", false),
            (10, "1f", false),
            (11, "1", true),
            (12, "1b", false),
            (14, ".Ldone", true),
            (16, "helloworld", true),
        ];
        let actual: Vec<(u32, &str, bool)> = decoded
            .iter()
            .map(|(l, _, s, d)| (*l, s.as_str(), *d))
            .collect();
        assert_eq!(actual, expected, "RISC-V semantic tokens mismatch: {decoded:?}");

        // 2. ARM64: `:lo12:` relocation not highlighted, `x0` register not highlighted, `=msg` highlighted
        let mut arm64_cfg = empty_test_config();
        arm64_cfg.instruction_set = Arch::ARM64;
        arm64_cfg.assembler = Assembler::Gas;
        let arm64_info = init_global_info(&arm64_cfg).unwrap();
        let arm64_store = init_test_store(&arm64_info);
        let arm64_src = "\
entry:
    adrp x0, msg
    add x0, x0, :lo12:msg
    ldr x1, =msg
    cbz x0, ext_err
    b.eq .Lexit
.Lexit:
    ret
msg: .asciz \"hi\"";
        let lsp_types::SemanticTokensResult::Tokens(a64_toks) = crate::get_semantic_tokens_resp(
            arm64_src,
            &arm64_cfg,
            &arm64_store.names_to_info.registers,
        ) else {
            panic!("Expected full semantic tokens");
        };
        let a64_actual: Vec<(u32, String, bool)> = decode_semantic_tokens(arm64_src, &a64_toks.data)
            .into_iter()
            .map(|(l, _, s, d)| (l, s, d))
            .collect();
        assert_eq!(
            a64_actual,
            vec![
                (0, "entry".to_string(), true),
                (1, "msg".to_string(), false),
                (2, "msg".to_string(), false),
                (3, "msg".to_string(), false),
                (4, "ext_err".to_string(), false),
                (5, ".Lexit".to_string(), false),
                (6, ".Lexit".to_string(), true),
                (8, "msg".to_string(), true),
            ]
        );

        // 3. ARM32: `@` comment ignored, `@function` attribute not highlighted
        let mut arm32_cfg = arm_test_config();
        arm32_cfg.assembler = Assembler::Gas;
        let arm32_info = init_global_info(&arm32_cfg).unwrap();
        let arm32_store = init_test_store(&arm32_info);
        let arm32_src = "\
.type main, @function
main:
    ldr r1, =hello @ comment mentioning main and fake:
    bl ext_fn
hello: .ascii \"ok\"";
        let lsp_types::SemanticTokensResult::Tokens(a32_toks) = crate::get_semantic_tokens_resp(
            arm32_src,
            &arm32_cfg,
            &arm32_store.names_to_info.registers,
        ) else {
            panic!("Expected full semantic tokens");
        };
        let a32_actual: Vec<(u32, String, bool)> = decode_semantic_tokens(arm32_src, &a32_toks.data)
            .into_iter()
            .map(|(l, _, s, d)| (l, s, d))
            .collect();
        assert_eq!(
            a32_actual,
            vec![
                (0, "main".to_string(), false),
                (1, "main".to_string(), true),
                (2, "hello".to_string(), false),
                (3, "ext_fn".to_string(), false),
                (4, "hello".to_string(), true),
            ]
        );

        // 4. x86-64 GAS: `$msg` strips `$`, `@PLT` strips `@PLT`, `.size main, .-main`, `.comm`, `%rax` skipped
        let x64_cfg = x86_x86_64_test_config();
        let x64_info = init_global_info(&x64_cfg).unwrap();
        let x64_store = init_test_store(&x64_info);
        let x64_src = "\
.comm buf, 16, 8
.globl main
main:
    movq $buf, %rdi
    leaq .LC0(%rip), %rsi
    call printf@PLT
    call *%rax
    jmp *%rbx
    ret
.size main, .-main
.LC0: .string \"x\"";
        let lsp_types::SemanticTokensResult::Tokens(x64_toks) =
            crate::get_semantic_tokens_resp(x64_src, &x64_cfg, &x64_store.names_to_info.registers)
        else {
            panic!("Expected full semantic tokens");
        };
        let x64_actual: Vec<(u32, String, bool)> = decode_semantic_tokens(x64_src, &x64_toks.data)
            .into_iter()
            .map(|(l, _, s, d)| (l, s, d))
            .collect();
        assert_eq!(
            x64_actual,
            vec![
                (0, "buf".to_string(), true),
                (1, "main".to_string(), false),
                (2, "main".to_string(), true),
                (3, "buf".to_string(), false),
                (4, ".LC0".to_string(), false),
                (5, "printf".to_string(), false),
                (9, "main".to_string(), false),
                (9, "main".to_string(), false),
                (10, ".LC0".to_string(), true),
            ]
        );

        // 5. x86 NASM: colon-less data label `msg db`, binary literal `101b` NOT highlighted, `;` comment skipped
        let mut nasm_cfg = nasm_test_config();
        nasm_cfg.instruction_set = Arch::X86_AND_X86_64;
        let nasm_src = "\
start:
    mov eax, 101b ; comment: start
    lea rdi, [rel msg]
    jmp short .done
.done:
    ret
msg db \"hello\", 0";
        let lsp_types::SemanticTokensResult::Tokens(nasm_toks) =
            crate::get_semantic_tokens_resp(nasm_src, &nasm_cfg, &x64_store.names_to_info.registers)
        else {
            panic!("Expected full semantic tokens");
        };
        let nasm_actual: Vec<(u32, String, bool)> =
            decode_semantic_tokens(nasm_src, &nasm_toks.data)
                .into_iter()
                .map(|(l, _, s, d)| (l, s, d))
                .collect();
        assert_eq!(
            nasm_actual,
            vec![
                (0, "start".to_string(), true),
                (2, "msg".to_string(), false),
                (3, ".done".to_string(), false),
                (4, ".done".to_string(), true),
                (6, "msg".to_string(), true),
            ]
        );
    }

    #[test]
    fn label_navigation_highlight_rename_and_symbols() {
        let mut rv_cfg = riscv_test_config();
        rv_cfg.assembler = Assembler::Gas;
        let info = init_global_info(&rv_cfg).unwrap();
        let store = init_test_store(&info);
        let uri = Uri::from_str("file:///labels_nav.S").unwrap();

        let src = "\
.LC0:
    .string \"hdr\"
func1:
    j .loop
    bne a0, x0, 1f
1:
    bnez a0, 1b
.loop:
    ret
func2:
    j .loop
    bne a1, x0, 1f
1:
    bnez a1, 1b
.loop:
    ret";
        let doc = FullTextDocument::new("riscv".to_string(), 0, src.to_string());

        // 1. Go-to-definition on scoped `.loop` inside func1 vs func2
        let goto_at = |line: u32, character: u32| -> Option<lsp_types::Range> {
            let params = lsp_types::GotoDefinitionParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line, character },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            };
            match crate::get_goto_def_resp(&doc, &rv_cfg, &store.names_to_info.registers, &params) {
                Some(lsp_types::GotoDefinitionResponse::Scalar(loc)) => Some(loc.range),
                _ => None,
            }
        };
        // `j .loop` on line 3 -> `.loop:` on line 7
        assert_eq!(goto_at(3, 8).map(|r| r.start.line), Some(7));
        // `j .loop` on line 10 -> `.loop:` on line 14 (NOT line 7!)
        assert_eq!(goto_at(10, 8).map(|r| r.start.line), Some(14));
        // `1f` on line 4 -> `1:` on line 5; `1b` on line 6 -> `1:` on line 5
        assert_eq!(goto_at(4, 16).map(|r| r.start.line), Some(5));
        assert_eq!(goto_at(6, 13).map(|r| r.start.line), Some(5));
        // `1f` on line 11 -> `1:` on line 12; `1b` on line 13 -> `1:` on line 12
        assert_eq!(goto_at(11, 16).map(|r| r.start.line), Some(12));
        assert_eq!(goto_at(13, 13).map(|r| r.start.line), Some(12));

        // 2. Find references: include_declaration true vs false (no duplicates, properly scoped!)
        let refs_at = |line: u32, character: u32, include_declaration: bool| -> Vec<u32> {
            let params = lsp_types::ReferenceParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line, character },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: lsp_types::ReferenceContext {
                    include_declaration,
                },
            };
            crate::get_ref_resp(&params, &doc, &rv_cfg, &store.names_to_info.registers)
                .into_iter()
                .map(|loc| loc.range.start.line)
                .collect()
        };
        assert_eq!(refs_at(14, 2, true), vec![10, 14]);
        assert_eq!(refs_at(14, 2, false), vec![10]);
        assert_eq!(refs_at(5, 0, true), vec![4, 5, 6]);
        assert_eq!(refs_at(5, 0, false), vec![4, 6]);

        // 3. Document highlight: WRITE on def, READ on refs
        let hl_params = lsp_types::DocumentHighlightParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 3, character: 8 },
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let hls = crate::get_document_highlight_resp(
            &hl_params,
            &doc,
            &rv_cfg,
            &store.names_to_info.registers,
        )
        .expect("Expected highlights for `.loop`");
        assert_eq!(hls.len(), 2);
        assert_eq!(hls[0].range.start.line, 3);
        assert_eq!(hls[0].kind, Some(lsp_types::DocumentHighlightKind::READ));
        assert_eq!(hls[1].range.start.line, 7);
        assert_eq!(hls[1].kind, Some(lsp_types::DocumentHighlightKind::WRITE));

        // 4. Prepare rename & rename: works for scoped `.loop`, refuses numeric `1:`
        let prep_num = crate::get_prepare_rename_resp(
            &TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 5, character: 0 },
            },
            &doc,
            &rv_cfg,
            &store.names_to_info.registers,
        );
        assert!(prep_num.is_none(), "Numeric local label must not be renameable");

        let prep_named = crate::get_prepare_rename_resp(
            &TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 10, character: 8 },
            },
            &doc,
            &rv_cfg,
            &store.names_to_info.registers,
        );
        assert!(matches!(
            prep_named,
            Some(lsp_types::PrepareRenameResponse::RangeWithPlaceholder { ref placeholder, .. })
                if placeholder == ".loop"
        ));

        let rename_edit = crate::get_rename_resp(
            &lsp_types::RenameParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line: 10, character: 8 },
                },
                new_name: ".Ldone2".to_string(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
            &doc,
            &rv_cfg,
            &store.names_to_info.registers,
        )
        .expect("Expected rename edit");
        let edits = &rename_edit.changes.unwrap()[&uri];
        let edited_lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
        assert_eq!(edited_lines, vec![10, 14]);
        assert!(edits.iter().all(|e| e.new_text == ".Ldone2"));

        // Invalid new name rejected
        assert!(
            crate::get_rename_resp(
                &lsp_types::RenameParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri: uri.clone() },
                        position: Position { line: 10, character: 8 },
                    },
                    new_name: "123bad".to_string(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
                &doc,
                &rv_cfg,
                &store.names_to_info.registers,
            )
            .is_none()
        );

        // 5. Document symbols: `.LC0` top-level VARIABLE, `func1` and `func2` FUNCTION with nested local children
        let syms = crate::get_document_symbols(
            src,
            &rv_cfg,
            &store.names_to_info.registers,
            &lsp_types::DocumentSymbolParams {
                text_document: TextDocumentIdentifier { uri },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            },
        )
        .expect("Expected document symbols");
        let top_names: Vec<(&str, lsp_types::SymbolKind)> =
            syms.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            top_names,
            vec![
                (".LC0", lsp_types::SymbolKind::VARIABLE),
                ("func1", lsp_types::SymbolKind::FUNCTION),
                ("func2", lsp_types::SymbolKind::FUNCTION),
            ]
        );
        let func1_children: Vec<&str> = syms[1]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(func1_children, vec!["1", ".loop"]);
        // Parent range must encompass its children and selection_range (LSP spec)
        for child in syms[1].children.as_ref().unwrap() {
            assert!(syms[1].range.start <= child.range.start);
            assert!(syms[1].range.end >= child.range.end);
        }
    }

    #[test]
    fn label_hover_completion_and_did_change_incremental_edit() {
        // 1. Code label hover, same-line data label hover, and colliding `loop:` vs `loop` instruction
        let x64_cfg = x86_x86_64_test_config();
        let src_loop_def = "\
loop:
    nop
    jmp lo<cursor>op
    loop loop
msg: .ascii \"hi\"
";
        let md_ref = hover_markdown(src_loop_def, &x64_cfg);
        assert!(md_ref.contains("label `loop` (line 1)"), "got:\n{md_ref}");
        assert!(md_ref.contains("nop"), "got:\n{md_ref}");

        let src_loop_instr = "\
loop:
    nop
    lo<cursor>op loop
";
        let md_instr = hover_markdown(src_loop_instr, &x64_cfg);
        assert!(
            md_instr.contains("loop [x86/x86-64]") || md_instr.contains("LOOP"),
            "Expected instruction hover for `loop` at statement head, got:\n{md_instr}"
        );

        let src_inline_data = "\
    leaq ms<cursor>g(%rip), %rax
msg: .ascii \"hello\"
";
        let md_data = hover_markdown(src_inline_data, &x64_cfg);
        assert_eq!(md_data, "`.ascii \"hello\"`");

        // 2. Completion ignores fake labels in block comments and offers directional `1b`/`1f`
        let comp_src = "\
/* fake_comment_label: 1 */
1:
    j <cursor>
1:
    ret
";
        let mut rv_cfg = riscv_test_config();
        rv_cfg.assembler = Assembler::Gas;
        let items = complete_items(comp_src, &rv_cfg, CompletionTriggerKind::INVOKED, None);
        assert!(!items.iter().any(|i| i.label == "fake_comment_label"));
        assert!(!items.iter().any(|i| i.label == "1"));
        assert!(items.iter().any(|i| i.label == "1b"));
        assert!(items.iter().any(|i| i.label == "1f"));

        // 3. Incremental DidChange computes tree-sitter edit against OLD doc without corrupting AST
        let uri = Uri::from_str("file:///inc_edit.S").unwrap();
        let mut doc_store = DocumentStore::new();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "asm".to_string(),
                    version: 0,
                    text: "// 中文注释\nfoo:\n    add %eax, %ebx\n".to_string(),
                },
            },
            &mut doc_store,
        );
        // Delete the first two lines in a single incremental edit
        let change = lsp_types::DidChangeTextDocumentParams {
            text_document: lsp_types::VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 1,
            },
            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range {
                    start: Position { line: 0, character: 0 },
                    end: Position { line: 2, character: 0 },
                }),
                range_length: None,
                text: String::new(),
            }],
        };
        crate::handle::handle_did_change_text_document_notification(&change, &mut doc_store)
            .unwrap();
        let doc = doc_store.text_store.get_document(&uri).unwrap();
        assert_eq!(doc.get_content(None), "    add %eax, %ebx\n");
        let tree_entry = doc_store.tree_store.get_mut(&uri).unwrap();
        let reparsed = tree_entry
            .parser
            .parse(doc.get_content(None), tree_entry.tree.as_ref())
            .expect("Expected valid incremental reparse");
        assert!(!reparsed.root_node().has_error());

        // 4. End-to-end LSP request dispatch for textDocument/semanticTokens/full
        let root_config = crate::RootConfig::default();
        let mut store = ServerStore::default();
        Arch::RISCV.setup_registers(&mut store.names_to_info.registers);
        let rv_uri = Uri::from_str("file:///dispatch.S").unwrap();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: rv_uri.clone(),
                    language_id: "riscv".to_string(),
                    version: 0,
                    text: "start:\n    j start\n".to_string(),
                },
            },
            &mut doc_store,
        );
        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let req = lsp_server::Request {
            id: lsp_server::RequestId::from(900),
            method: "textDocument/semanticTokens/full".to_string(),
            params: serde_json::json!({ "textDocument": { "uri": rv_uri.as_str() } }),
        };
        crate::handle::handle_request(req, &server_conn, &root_config, &mut doc_store, &store)
            .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                assert!(resp.error.is_none());
                let data = resp.result.unwrap()["data"].as_array().unwrap().clone();
                // 2 tokens (start def + start ref) * 5 u32s = 10 integers
                assert_eq!(data.len(), 10);
            }
            other => panic!("Expected semantic tokens response, got {other:?}"),
        }
    }
}
