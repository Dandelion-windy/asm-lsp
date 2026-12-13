#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        path::PathBuf,
        str::FromStr,
    };

    use lsp_types::{
        CompletionContext, CompletionItemKind, CompletionParams, CompletionTriggerKind,
        DidOpenTextDocumentParams, HoverContents, HoverParams, MarkupContent, MarkupKind,
        PartialResultParams, Position, TextDocumentIdentifier, TextDocumentItem,
        TextDocumentPositionParams, Uri, WorkDoneProgressParams,
    };

    use crate::{
        Arch, Assembler, BINCODE_CFG, Config, ConfigOptions, Directive, DocumentStore, Instruction,
        Register, ServerStore, analyze_standalone, get_comp_resp_analyzed, get_completes,
        get_hover_resp_analyzed,
    };

    fn test_config(instruction_set: Arch, assembler: Assembler) -> Config {
        Config {
            version: None,
            assembler,
            instruction_set,
            opts: Some(ConfigOptions::default()),
        }
    }

    fn avr_test_config() -> Config {
        test_config(Arch::Avr, Assembler::Avr)
    }

    fn arm_test_config() -> Config {
        test_config(Arch::ARM, Assembler::Gas)
    }

    fn riscv_test_config() -> Config {
        test_config(Arch::RISCV, Assembler::Gas)
    }

    fn x86_x86_64_test_config() -> Config {
        test_config(Arch::X86_AND_X86_64, Assembler::Gas)
    }

    fn masm_test_config() -> Config {
        test_config(Arch::X86_AND_X86_64, Assembler::Masm)
    }

    fn nasm_test_config() -> Config {
        test_config(Arch::X86_AND_X86_64, Assembler::Nasm)
    }

    fn fasm_test_config() -> Config {
        test_config(Arch::X86_AND_X86_64, Assembler::Fasm)
    }

    fn init_test_store(config: &Config) -> ServerStore {
        let mut store = ServerStore::default();
        config
            .instruction_set
            .setup_instructions(&mut store.names_to_info.instructions);
        config
            .instruction_set
            .setup_registers(&mut store.names_to_info.registers);
        config
            .assembler
            .setup_directives(&mut store.names_to_info.directives);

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

    fn strip_cursor(source: &str) -> (String, Position) {
        for (line_num, line) in source.lines().enumerate() {
            if let Some((idx, _)) = line.match_indices("<cursor>").next() {
                return (
                    source.replace("<cursor>", ""),
                    Position {
                        line: line_num as u32,
                        character: idx as u32,
                    },
                );
            }
        }
        panic!("No <cursor> marker found");
    }

    fn hover_markdown(source: &str, config: &Config) -> String {
        let store = init_test_store(config);
        let (source_code, position) = strip_cursor(source);
        let hover_params = HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Uri::from_str("file://").unwrap(),
                },
                position,
            },
            work_done_progress_params: WorkDoneProgressParams {
                work_done_token: None,
            },
        };
        let analysis = analyze_standalone(&source_code, config, &store.names_to_info.registers);
        let resp = get_hover_resp_analyzed(&hover_params, &source_code, &analysis, &store)
            .expect("Received empty hover response");

        match resp.contents {
            HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }) => value,
            other => panic!("Invalid hover response contents: {other:?}"),
        }
    }

    fn test_hover(source: &str, expected: &str, config: &Config) {
        let cleaned = hover_markdown(source, config)
            .replace("\n\n\n\n", "\n\n")
            .replace("\n\n\n", "\n\n");
        assert_eq!(expected, cleaned);
    }

    fn complete_items(
        source: &str,
        config: &Config,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) -> Vec<lsp_types::CompletionItem> {
        let store = init_test_store(config);
        let (source_code, position) = strip_cursor(source);
        let params = CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Uri::from_str("file:///test.S").unwrap(),
                },
                position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: Some(CompletionContext {
                trigger_kind,
                trigger_character,
            }),
        };
        let analysis = analyze_standalone(&source_code, config, &store.names_to_info.registers);
        get_comp_resp_analyzed(
            &source_code,
            &params,
            &analysis,
            &store.completion_items,
            None,
            false,
        )
        .map_or_default(|list| list.items)
    }

    fn test_autocomplete(
        source: &str,
        config: &Config,
        expected_kind: CompletionItemKind,
        trigger_kind: CompletionTriggerKind,
        trigger_character: Option<String>,
    ) {
        let items = complete_items(source, config, trigger_kind, trigger_character);
        assert!(!items.is_empty());
        for comp in &items {
            assert_eq!(comp.kind, Some(expected_kind));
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
            &x86_x86_64_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_1() {
        test_register_autocomplete(
            "ldi	r<cursor>",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_2() {
        test_register_autocomplete(
            "ldi	r1<cursor>,0xC0",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_reg_comps_3() {
        test_register_autocomplete(
            "fmuls	r16,r1<cursor>",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_1() {
        test_instruction_autocomplete(
            "l<cursor>	r1",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_2() {
        test_instruction_autocomplete(
            "ld<cursor>	r1,0xC0",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_arch_it_provides_instr_comps_3() {
        test_instruction_autocomplete(
            "f<cursor>	r16,r1",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_no_args() {
        test_directive_autocomplete(
            ".und<cursor>",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_args_1() {
        test_directive_autocomplete(
            ".or<cursor> 0x120 ; Set SRAM address to hex 120",
            &avr_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }

    #[test]
    fn handle_autocomplete_avr_assembler_it_provides_dir_comps_args_2() {
        test_directive_autocomplete(
            ".incl<cursor> <foo>",
            &avr_test_config(),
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
            &avr_test_config(),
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
            &avr_test_config(),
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
                    text_document: TextDocumentIdentifier { uri },
                    position: Position { line: 0, character: col },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            };
            let analysis = analyze_standalone(src, &cfg, &store.names_to_info.registers);
            let hover = get_hover_resp_analyzed(&params, src, &analysis, &store)
                .unwrap_or_else(|| panic!("Expected hover at col {col} in `{src}`"));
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
                text_document: TextDocumentIdentifier { uri },
                position: Position { line: 0, character: 9 },
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            context: None,
        };
        let analysis = analyze_standalone(sig_src, &cfg, &store.names_to_info.registers);
        let sig = crate::get_sig_help_resp_analyzed(
            sig_src,
            &sig_params,
            &analysis,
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
            &x86_x86_64_test_config(),
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_label_data_2() {
        test_hover(
            r"data_ite<cursor>ms:
	.long 1, 2, 3
            ",
            r"`.long 1, 2, 3`",
            &x86_x86_64_test_config(),
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_label_data_3() {
        test_hover(
            r"data_ite<cursor>ms:
	.float 1.1, 2.2, 3.3
            ",
            r"`.float 1.1, 2.2, 3.3`",
            &x86_x86_64_test_config(),
        );
    }

    // Demangling
    #[test]
    fn handle_hover_it_demangles_cpp_1() {
        test_hover(
            "	call	<cursor>_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc@PLT",
            "std::basic_ostream<char, std::char_traits<char> >& std::operator<< <std::char_traits<char> >(std::basic_ostream<char, std::char_traits<char> >&, char const*)",
            &x86_x86_64_test_config(),
        );
    }

    #[test]
    fn handle_hover_it_demangles_cpp_2() {
        test_hover(
            "	leaq	_ZSt4c<cursor>out(%rip), %rdi",
            "std::cout",
            &x86_x86_64_test_config(),
        );
    }

    #[test]
    fn handle_hover_it_demangles_cpp_3() {
        test_hover(
            "	movq	_ZSt4endlIcSt<cursor>11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_@GOTPCREL(%rip), %rax",
            "std::basic_ostream<char, std::char_traits<char> >& std::endl<char, std::char_traits<char> >(std::basic_ostream<char, std::char_traits<char> >&)",
            &x86_x86_64_test_config(),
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
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_gas_it_provides_directive_completes_2() {
        test_directive_autocomplete(
            r#"	.fil<cursor>	"a.cpp""#,
            &x86_x86_64_test_config(),
            CompletionTriggerKind::INVOKED,
            None,
        );
    }
    #[test]
    fn handle_autocomplete_gas_it_provides_directive_completes_3() {
        test_directive_autocomplete(
            ".<cursor>",
            &x86_x86_64_test_config(),
            CompletionTriggerKind::TRIGGER_CHARACTER,
            Some(".".to_string()),
        );
    }

    #[test]
    fn handle_hover_gas_it_provides_directive_info_1() {
        let md = hover_markdown(r#"	.f<cursor>ile	"a.cpp"#, &x86_x86_64_test_config());
        assert!(md.contains(".file [gas]"), "Got:\n{md}");
        assert!(md.contains("logical file"), "Got:\n{md}");
        assert!(
            md.contains("https://sourceware.org/binutils/docs/as/File.html"),
            "Got:\n{md}"
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_directive_info_2() {
        let md = hover_markdown(".<cursor>text", &x86_x86_64_test_config());
        assert!(md.contains(".text [gas]"), "Got:\n{md}");
        assert!(md.contains("text subsection"), "Got:\n{md}");
        assert!(
            md.contains("https://sourceware.org/binutils/docs/as/Text.html"),
            "Got:\n{md}"
        );
    }
    #[test]
    fn handle_hover_gas_it_provides_directive_info_3() {
        let md = hover_markdown("	.glob<cursor>l	main", &x86_x86_64_test_config());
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
switch to AT&T syntax",
            &nasm_test_config(),
        );
    }

    /**************************************************************************
     * Serialization Tests
     *************************************************************************/
    #[test]
    fn serialized_local_registers_are_valid() {
        for (ser, arch) in [
            (include_bytes!("serialized/registers/x86").as_slice(), Arch::X86),
            (
                include_bytes!("serialized/registers/x86_64").as_slice(),
                Arch::X86_64,
            ),
            (include_bytes!("serialized/registers/avr").as_slice(), Arch::Avr),
        ] {
            let regs = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
                .unwrap()
                .0;
            assert_ne!(regs, Vec::new());
            assert!(regs.iter().all(|r| r.arch == arch));
        }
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
    fn serialized_avr_instructions_are_valid() {
        let avr_ser = include_bytes!("serialized/opcodes/avr");
        let avr = bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(avr_ser, BINCODE_CFG)
            .unwrap()
            .0;
        assert_ne!(avr, Vec::new());
        assert!(avr.iter().all(|i| i.arch == Arch::Avr));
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
                    text_document: TextDocumentIdentifier { uri },
                    position: Position { line: 0, character: col },
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            };
            let analysis = analyze_standalone(src, &cfg, &store.names_to_info.registers);
            let hover = get_hover_resp_analyzed(&params, src, &analysis, &store)
                .unwrap_or_else(|| panic!("Expected hover at col {col} ({arch}) in `{src}`"));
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
    fn serialized_local_directives_are_valid() {
        for (ser, assem) in [
            (
                include_bytes!("serialized/directives/masm").as_slice(),
                Assembler::Masm,
            ),
            (
                include_bytes!("serialized/directives/nasm").as_slice(),
                Assembler::Nasm,
            ),
            (
                include_bytes!("serialized/directives/avr").as_slice(),
                Assembler::Avr,
            ),
            (
                include_bytes!("serialized/directives/fasm").as_slice(),
                Assembler::Fasm,
            ),
        ] {
            let dirs = bincode::borrow_decode_from_slice::<Vec<Directive>, _>(ser, BINCODE_CFG)
                .unwrap()
                .0;
            assert_ne!(dirs, Vec::new());
            assert!(dirs.iter().all(|d| d.assembler == assem));
        }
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
        let mut store = init_test_store(&config);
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
        let root_cfg = crate::RootConfig {
            default_config: Some(config),
            projects: None,
            has_explicit_default_config: true,
        };
        let req = lsp_server::Request {
            id: req_id.clone(),
            method: "textDocument/hover".to_string(),
            params: serde_json::to_value(&hover_params).unwrap(),
        };
        crate::handle::handle_request(req, &server_conn, &root_cfg, &mut doc_store, &mut store)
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
        let arm64_config = test_config(Arch::ARM64, Assembler::Gas);
        let mut store = init_test_store(&arm64_config);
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
            let root_cfg = crate::RootConfig {
                default_config: Some(arm64_config.clone()),
                projects: None,
                has_explicit_default_config: true,
            };
            let req = lsp_server::Request {
                id: req_id.clone(),
                method: "textDocument/hover".to_string(),
                params: serde_json::to_value(&hover_params).unwrap(),
            };
            crate::handle::handle_request(req, &server_conn, &root_cfg, &mut doc_store, &mut store)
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
        crate::handle::handle_request(req, &server_conn, &root_config, &mut doc_store, &mut store)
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
        let mut store = ServerStore {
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
        crate::handle::handle_request(
            req_x86,
            &server_conn,
            &root_config,
            &mut doc_store,
            &mut store,
        )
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
            &mut store,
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
        let mut store = ServerStore {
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
        crate::handle::handle_request(
            req_cfg,
            &server_conn,
            &root_config,
            &mut doc_store,
            &mut store,
        )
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
        crate::handle::handle_request(
            req_diag,
            &server_conn,
            &root_config,
            &mut doc_store,
            &mut store,
        )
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
        let mut store = ServerStore {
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
        let mut pull_diag = |id: i32, doc_store: &mut DocumentStore| -> Vec<serde_json::Value> {
            let req = lsp_server::Request {
                id: lsp_server::RequestId::from(id),
                method: "textDocument/diagnostic".to_string(),
                params: serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
            };
            crate::handle::handle_request(req, &server_conn, &root_config, doc_store, &mut store)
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
        crate::handle::handle_did_change_text_document_notification(&break_change, &mut doc_store);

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
        crate::handle::handle_did_change_text_document_notification(&fix_change, &mut doc_store);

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
        crate::handle::handle_did_change_text_document_notification(&full_change, &mut doc_store);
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
        let mut store = ServerStore {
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
        let mut pull_diag = |id: i32, doc_store: &mut DocumentStore| -> Vec<serde_json::Value> {
            let req = lsp_server::Request {
                id: lsp_server::RequestId::from(id),
                method: "textDocument/diagnostic".to_string(),
                params: serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
            };
            crate::handle::handle_request(req, &server_conn, &root_config, doc_store, &mut store)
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
        crate::handle::handle_did_change_text_document_notification(&break_change, &mut doc_store);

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
        crate::handle::handle_did_change_text_document_notification(&fix_change, &mut doc_store);

        let items = pull_diag(302, &mut doc_store);
        assert!(
            items.is_empty(),
            "Expected diagnostics to clear immediately after unsaved fix, got: {items:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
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
        let rv_gas = riscv_test_config();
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
        let arm64_cfg = test_config(Arch::ARM64, Assembler::Gas);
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
            &x86_x86_64_test_config(),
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
                text_document: TextDocumentIdentifier { uri },
                position: Position { line: 0, character: 9 },
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            context: None,
        };
        let analysis = analyze_standalone(sig_src, &x64_cfg, &store.names_to_info.registers);
        let sig = crate::get_sig_help_resp_analyzed(
            sig_src,
            &sig_params,
            &analysis,
            &store.names_to_info.instructions,
        )
        .expect("Expected signature help for Intel SDM `add`");
        let sig_doc = format!("{:?}", sig.signatures[0].documentation);
        assert!(sig_doc.contains("ADD "), "Unexpected x86 sig doc: {sig_doc}");

        // 2. GNU binutils-gdb `.texi` GAS directives hover
        let gas_cfg = x86_x86_64_test_config();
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
        let index = crate::TextIndex::new(src);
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
            let line_str = index.line_text(src, line).unwrap();
            let s_byte = index.line_col_to_byte(src, Position::new(line, start));
            let e_byte = index.line_col_to_byte(src, Position::new(line, start + tok.length));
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
        let rv_cfg = riscv_test_config();
        let rv_store = init_test_store(&rv_cfg);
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
        let rv_analysis = analyze_standalone(rv_src, &rv_cfg, &rv_store.names_to_info.registers);
        let lsp_types::SemanticTokensResult::Tokens(rv_toks) =
            crate::get_semantic_tokens_resp_analyzed(&rv_analysis)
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
        let arm64_cfg = test_config(Arch::ARM64, Assembler::Gas);
        let arm64_store = init_test_store(&arm64_cfg);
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
        let arm64_analysis =
            analyze_standalone(arm64_src, &arm64_cfg, &arm64_store.names_to_info.registers);
        let lsp_types::SemanticTokensResult::Tokens(a64_toks) =
            crate::get_semantic_tokens_resp_analyzed(&arm64_analysis)
        else {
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
        let arm32_cfg = arm_test_config();
        let arm32_store = init_test_store(&arm32_cfg);
        let arm32_src = "\
.type main, @function
main:
    ldr r1, =hello @ comment mentioning main and fake:
    bl ext_fn
hello: .ascii \"ok\"";
        let arm32_analysis =
            analyze_standalone(arm32_src, &arm32_cfg, &arm32_store.names_to_info.registers);
        let lsp_types::SemanticTokensResult::Tokens(a32_toks) =
            crate::get_semantic_tokens_resp_analyzed(&arm32_analysis)
        else {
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
        let x64_store = init_test_store(&x64_cfg);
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
        let x64_analysis = analyze_standalone(x64_src, &x64_cfg, &x64_store.names_to_info.registers);
        let lsp_types::SemanticTokensResult::Tokens(x64_toks) =
            crate::get_semantic_tokens_resp_analyzed(&x64_analysis)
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
        let nasm_cfg = nasm_test_config();
        let nasm_src = "\
start:
    mov eax, 101b ; comment: start
    lea rdi, [rel msg]
    jmp short .done
.done:
    ret
msg db \"hello\", 0";
        let nasm_analysis =
            analyze_standalone(nasm_src, &nasm_cfg, &x64_store.names_to_info.registers);
        let lsp_types::SemanticTokensResult::Tokens(nasm_toks) =
            crate::get_semantic_tokens_resp_analyzed(&nasm_analysis)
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
        let rv_cfg = riscv_test_config();
        let store = init_test_store(&rv_cfg);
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
        let analysis = analyze_standalone(src, &rv_cfg, &store.names_to_info.registers);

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
            match crate::get_goto_def_resp_analyzed(&analysis, &params) {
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
            crate::get_ref_resp_analyzed(&params, &analysis)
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
        let hls = crate::get_document_highlight_resp_analyzed(&hl_params, &analysis)
            .expect("Expected highlights for `.loop`");
        assert_eq!(hls.len(), 2);
        assert_eq!(hls[0].range.start.line, 3);
        assert_eq!(hls[0].kind, Some(lsp_types::DocumentHighlightKind::READ));
        assert_eq!(hls[1].range.start.line, 7);
        assert_eq!(hls[1].kind, Some(lsp_types::DocumentHighlightKind::WRITE));

        // 4. Prepare rename & rename: works for scoped `.loop`, refuses numeric `1:`
        let prep_num = crate::get_prepare_rename_resp_analyzed(
            &TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 5, character: 0 },
            },
            &analysis,
        );
        assert!(prep_num.is_none(), "Numeric local label must not be renameable");

        let prep_named = crate::get_prepare_rename_resp_analyzed(
            &TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 10, character: 8 },
            },
            &analysis,
        );
        assert!(matches!(
            prep_named,
            Some(lsp_types::PrepareRenameResponse::RangeWithPlaceholder { ref placeholder, .. })
                if placeholder == ".loop"
        ));

        let rename_edit = crate::get_rename_resp_analyzed(
            &lsp_types::RenameParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line: 10, character: 8 },
                },
                new_name: ".Ldone2".to_string(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
            &analysis,
        )
        .expect("Expected rename edit");
        let edits = &rename_edit.changes.unwrap()[&uri];
        let edited_lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
        assert_eq!(edited_lines, vec![10, 14]);
        assert!(edits.iter().all(|e| e.new_text == ".Ldone2"));

        // Invalid new name rejected
        assert!(
            crate::get_rename_resp_analyzed(
                &lsp_types::RenameParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri: uri.clone() },
                        position: Position { line: 10, character: 8 },
                    },
                    new_name: "123bad".to_string(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
                &analysis,
            )
            .is_none()
        );

        // 5. Document symbols: `.LC0` top-level VARIABLE, `func1` and `func2` FUNCTION with nested local children
        let syms = crate::get_document_symbols_analyzed(src, &analysis);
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
        let rv_cfg = riscv_test_config();
        let items = complete_items(comp_src, &rv_cfg, CompletionTriggerKind::INVOKED, None);
        assert!(!items.iter().any(|i| i.label == "fake_comment_label"));
        assert!(!items.iter().any(|i| i.label == "1"));
        assert!(items.iter().any(|i| i.label == "1b"));
        assert!(items.iter().any(|i| i.label == "1f"));

        // 3. Incremental DidChange invalidates analysis cache and updates text cleanly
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
        // Populate analysis cache first, then delete the first two lines in an incremental edit
        let root_cfg_tmp = crate::RootConfig::default();
        let mut store_tmp = ServerStore::default();
        let before =
            crate::get_or_analyze_document(&uri, &root_cfg_tmp, &mut doc_store, &mut store_tmp)
                .expect("Expected cached analysis");
        assert_eq!(before.labels.defs.len(), 1);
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
        crate::handle::handle_did_change_text_document_notification(&change, &mut doc_store);
        let doc = doc_store.text_store.get_document(&uri).unwrap();
        assert_eq!(doc.get_content(None), "    add %eax, %ebx\n");
        let after =
            crate::get_or_analyze_document(&uri, &root_cfg_tmp, &mut doc_store, &mut store_tmp)
                .expect("Expected fresh analysis after edit");
        assert!(after.labels.defs.is_empty());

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
        crate::handle::handle_request(req, &server_conn, &root_config, &mut doc_store, &mut store)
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

    #[test]
    fn c_preprocessor_full_feature_torture_test() {
        use crate::lsp::preprocessor::{
            HeaderCache, MacroRefKind, expander::format_tokens, preprocess_document,
        };
        use crate::{CompileEnv, ToolchainInfo};

        let rv_cfg = riscv_test_config();

        // 1. Higher-order macro (`MAP(REGS, PUSH)`), `##` pasting, `#` stringification,
        //    variadic `__VA_ARGS__` + GNU `, ## __VA_ARGS__` + C23 `__VA_OPT__`,
        //    Prosser hide-set recursion, `#if` constant expressions, `#undef` scoping,
        //    multi-line invocations, and unclosed call rollback.
        let src = r#"#define concat_temp(x, y) x ## y
#define concat(x, y) concat_temp(x, y)
#define MAP(c, f) c(f)

#if (1 << 5) == 32 && ('A' == 65) && (0b1010 == 0xA) && (-1 < 0) && !(-1 < 0U) && (0 && (1 / 0) ? 0 : 1)
#define LOAD  lw
#define STORE sw
#define XLEN  4
#else
#define LOAD  ld
#define STORE sd
#define XLEN  8
#endif

#define REGS_LO(f) \
    f(1) f(3)
#define PUSH(n) STORE concat(x, n), (n * XLEN)(sp);
#define STR(x) #x
#define LOG(fmt, ...) .asciz fmt, ##__VA_ARGS__
#define OPT(a, ...) a __VA_OPT__(+ __VA_ARGS__)
#define SELF (1 + SELF)
#define INC(x) ((x) + 1)

#define SCOPED 10
    li a0, SCOPED
#undef SCOPED
#define SCOPED 20
    li a1, SCOPED

    MAP(
        REGS_LO,
        PUSH
    )
    .ascii STR(hello   world)
    LOG("only_fmt")
    LOG("with_arg", 1, 2)
    .word OPT(10)
    .word OPT(10, 5)
    .word SELF
    .word INC(INC(5))
    .word __LINE__
"#;
        let mut cache = HeaderCache::default();
        let prep = preprocess_document(
            src,
            None,
            &rv_cfg,
            &CompileEnv::default(),
            &ToolchainInfo::default(),
            &mut cache,
        );

        // Inactive `#else` branch (`lines 9..=11`) must be marked inactive
        assert!(prep.is_line_inactive(9));
        assert!(prep.is_line_inactive(10));
        assert!(prep.is_line_inactive(11));
        assert!(!prep.is_line_inactive(5));

        let expanded_texts: Vec<String> = prep
            .expanded_lines
            .iter()
            .map(|l| format_tokens(&l.tokens))
            .collect();

        assert!(expanded_texts.iter().any(|s| s == "li a0, 10"), "{expanded_texts:?}");
        assert!(expanded_texts.iter().any(|s| s == "li a1, 20"), "{expanded_texts:?}");
        assert!(
            expanded_texts
                .iter()
                .any(|s| s == "sw x1, (1 * 4)(sp); sw x3, (3 * 4)(sp);"),
            "Expected higher-order MAP(REGS_LO, PUSH) expansion, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == r#".ascii "hello world""#),
            "Expected `#` stringification collapsing spaces, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == r#".asciz "only_fmt""#),
            "Expected GNU `, ## __VA_ARGS__` comma elision, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == r#".asciz "with_arg", 1, 2"#),
            "Expected variadic args kept, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == ".word 10"),
            "Expected empty __VA_OPT__, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == ".word 10 + 5"),
            "Expected non-empty __VA_OPT__, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == ".word (1 + SELF)"),
            "Expected Prosser hide-set to terminate self-recursion, got: {expanded_texts:?}"
        );
        assert!(
            expanded_texts.iter().any(|s| s == ".word ((((5) + 1)) + 1)"),
            "Expected nested self-argument INC(INC(5)) expansion, got: {expanded_texts:?}"
        );

        // Verify `INC(INC(5))` evaluated constant value == 7
        let inc_ref = prep
            .refs
            .iter()
            .find(|r| {
                prep.macros[r.macro_id.0].name.as_ref() == "INC"
                    && r.kind == MacroRefKind::Invocation
                    && r.const_value.is_some_and(|cv| cv.as_i64() == 7)
            });
        assert!(inc_ref.is_some(), "Expected INC(INC(5)) const_value == 7");

        // 2. ARM64 `#` immediate inside function-like macro must NOT be treated as stringification
        let arm64_cfg = test_config(Arch::ARM64, Assembler::Gas);
        let arm_src = "#define VAL 42\n#define MOV_IMM(reg) mov reg, #VAL\n    MOV_IMM(x0)\n";
        let arm_prep = preprocess_document(
            arm_src,
            None,
            &arm64_cfg,
            &CompileEnv::default(),
            &ToolchainInfo::default(),
            &mut cache,
        );
        assert_eq!(format_tokens(&arm_prep.expanded_lines[0].tokens), "mov x0, #42");

        // 3. Unclosed function-like macro call while mid-typing must NOT drop subsequent labels
        let mid_typing = "#define FOO(x) x\n    FOO(\nafter_label:\n    ret\n";
        let mid_analysis = analyze_standalone(mid_typing, &rv_cfg, &HashMap::new());
        assert!(
            mid_analysis
                .labels
                .defs
                .iter()
                .any(|d| d.name == "after_label"),
            "Expected label after unclosed macro call to survive rollback"
        );
    }

    #[test]
    fn compile_commands_env_extraction_and_clangd_macro_lsp_e2e() {
        let tmp_root = std::env::temp_dir().join(format!(
            "asm_lsp_macro_e2e_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);

        let proj_dir = tmp_root.join("proj");
        let inc_dir = proj_dir.join("include");
        let asm_inc_dir = inc_dir.join("asm");
        let src_dir = proj_dir.join("src");
        std::fs::create_dir_all(&asm_inc_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        // Forced pre-include (`-include pre.h`)
        std::fs::write(
            inc_dir.join("pre.h"),
            "#pragma once\n#define PRE_CONST 64\n",
        )
        .unwrap();

        // `<asm/linkage.h>` with kernel-style label-generating macro
        let linkage_h = asm_inc_dir.join("linkage.h");
        std::fs::write(
            &linkage_h,
            "#ifndef _ASM_LINKAGE_H\n\
             #define _ASM_LINKAGE_H\n\
             #define SYM_FUNC_START(name) .globl name; name:\n\
             #define HDR_OFFSET (PRE_CONST + CLI_EXTRA)\n\
             #endif\n",
        )
        .unwrap();
        let linkage_canon = linkage_h.canonicalize().unwrap();

        // Local `"local_regs.h"`
        let local_h = src_dir.join("local_regs.h");
        std::fs::write(&local_h, "#define SAVED_REG t0\n").unwrap();

        // Full ysyx/kernel-style RISC-V `.S` file
        let trap_s = src_dir.join("trap.S");
        let trap_src = "\
#include <asm/linkage.h>
#include \"local_regs.h\"

#define concat_temp(x, y) x ## y
#define concat(x, y) concat_temp(x, y)
#define MAP(c, f) c(f)

#if __riscv_xlen == 32
#define LOAD  lw
#define STORE sw
#define XLEN  4
#else
#define LOAD  ld
#define STORE sd
#define XLEN  8
#endif

#define REGS_LO(f) f(1) f(3)
#define PUSH(n) STORE concat(x, n), (n * XLEN)(sp);
#define NR_REGS 32
#define OFFSET_CAUSE ((NR_REGS + 0) * XLEN)

SYM_FUNC_START(my_trap_entry)
    STORE SAVED_REG, OFFSET_CAUSE(sp)
    MAP(REGS_LO, PUSH)
    li a0, HDR_OFFSET
    call my_trap_entry
    mret
";
        std::fs::write(&trap_s, trap_src).unwrap();
        let trap_canon = trap_s.canonicalize().unwrap();
        let proj_canon = proj_dir.canonicalize().unwrap();

        // compile_commands.json using shell-escaped `command` string with relative `-I`, `-include`, `-D`, `-U`, `-Wp,-D...`
        let cc_json = serde_json::json!([
            {
                "directory": proj_canon.display().to_string(),
                "file": "src/trap.S",
                "command": "riscv64-linux-gnu-gcc -Iinclude -include include/pre.h -DCLI_EXTRA=16 -DDROP_ME=1 -UDROP_ME -Wp,-DFROM_WP=7 -march=rv32im_zicsr -mabi=ilp32 -c src/trap.S -o build/trap.o"
            }
        ]);
        std::fs::write(
            proj_canon.join("compile_commands.json"),
            serde_json::to_string_pretty(&cc_json).unwrap(),
        )
        .unwrap();

        // Verify CompileEnv extraction directly
        let raw_db: compile_commands::CompilationDatabase =
            serde_json::from_value(cc_json).unwrap();
        let env = crate::CompileEnv::from_command(&raw_db[0]);
        assert_eq!(env.include_dirs, vec![inc_dir.canonicalize().unwrap()]);
        assert_eq!(env.forced_includes.len(), 1);
        assert_eq!(env.cli_macros.len(), 4);

        let uri = Uri::from_str(&format!("file://{}", trap_canon.display())).unwrap();
        let root_config = crate::RootConfig::default();
        let mut store = ServerStore {
            client_supports_snippets: true,
            ..Default::default()
        };
        Arch::RISCV.setup_instructions(&mut store.names_to_info.instructions);
        Arch::RISCV.setup_registers(&mut store.names_to_info.registers);
        Assembler::Gas.setup_directives(&mut store.names_to_info.directives);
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

        let mut doc_store = DocumentStore::new();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "asm".to_string(),
                    version: 0,
                    text: trap_src.to_string(),
                },
            },
            &mut doc_store,
        );

        let (server_conn, client_conn) = lsp_server::Connection::memory();
        let send_req = |id: i32,
                        method: &str,
                        params: serde_json::Value,
                        doc_store: &mut DocumentStore,
                        store: &mut ServerStore|
         -> serde_json::Value {
            let req = lsp_server::Request {
                id: lsp_server::RequestId::from(id),
                method: method.to_string(),
                params,
            };
            crate::handle::handle_request(req, &server_conn, &root_config, doc_store, store)
                .unwrap();
            match client_conn.receiver.recv().unwrap() {
                lsp_server::Message::Response(resp) => {
                    assert!(resp.error.is_none(), "Error on {method}: {:?}", resp.error);
                    resp.result.unwrap()
                }
                other => panic!("Expected Response, got {other:?}"),
            }
        };

        // 1. Clangd-style Hover on `STORE` (line 23, col 5): macro def + expansion `sw` + RISC-V `sw` doc!
        let hover_store = send_req(
            1,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 23, "character": 5 }
            }),
            &mut doc_store,
            &mut store,
        );
        let store_md = hover_store["contents"]["value"].as_str().unwrap();
        assert!(store_md.contains("### macro `STORE`"), "got:\n{store_md}");
        assert!(store_md.contains("#define STORE sw"), "got:\n{store_md}");
        assert!(store_md.contains("Expands to:\n```asm\nsw\n```"), "got:\n{store_md}");
        assert!(store_md.contains("sw [riscv]"), "Expected underlying `sw` doc, got:\n{store_md}");

        // 2. Clangd-style Hover on `OFFSET_CAUSE` (line 23, col 24): expansion + evaluated constant `128 (0x80)`!
        let hover_off = send_req(
            2,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 23, "character": 24 }
            }),
            &mut doc_store,
            &mut store,
        );
        let off_md = hover_off["contents"]["value"].as_str().unwrap();
        assert!(off_md.contains("### macro `OFFSET_CAUSE`"), "got:\n{off_md}");
        assert!(off_md.contains("Expands to: `((32 + 0) * 4)`"), "got:\n{off_md}");
        assert!(off_md.contains("Value: `128` (`0x80`)"), "got:\n{off_md}");

        // 3. Clangd-style Hover on `MAP` (line 24, col 5): multi-statement formatted expansion!
        let hover_map = send_req(
            3,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 24, "character": 5 }
            }),
            &mut doc_store,
            &mut store,
        );
        let map_md = hover_map["contents"]["value"].as_str().unwrap();
        assert!(map_md.contains("### macro `MAP`"), "got:\n{map_md}");
        assert!(map_md.contains("sw x1, (1 * 4)(sp);"), "got:\n{map_md}");
        assert!(map_md.contains("sw x3, (3 * 4)(sp);"), "got:\n{map_md}");

        // 4. Hover on `HDR_OFFSET` (line 25, col 12): header origin + `-include pre.h` (64) + `-DCLI_EXTRA=16` = 80 (0x50)!
        let hover_hdr = send_req(
            4,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 25, "character": 12 }
            }),
            &mut doc_store,
            &mut store,
        );
        let hdr_md = hover_hdr["contents"]["value"].as_str().unwrap();
        assert!(hdr_md.contains("linkage.h:4"), "got:\n{hdr_md}");
        assert!(hdr_md.contains("Value: `80` (`0x50`)"), "got:\n{hdr_md}");

        // 5. Hover on `#include <asm/linkage.h>` (line 0, col 14): header hover with resolved path!
        let hover_inc = send_req(
            5,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 0, "character": 14 }
            }),
            &mut doc_store,
            &mut store,
        );
        let inc_md = hover_inc["contents"]["value"].as_str().unwrap();
        assert!(inc_md.contains("### header `linkage.h`"), "got:\n{inc_md}");
        assert!(inc_md.contains(&linkage_canon.display().to_string()), "got:\n{inc_md}");

        // 6. Hover inside inactive `#else` branch (line 13: `#define STORE sd`) returns null
        let hover_inactive = send_req(
            6,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 13, "character": 10 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert!(hover_inactive.is_null(), "Expected null in inactive branch, got {hover_inactive}");

        // 7. Cross-file Go-to-Definition on `HDR_OFFSET` -> `include/asm/linkage.h` line 3!
        let def_hdr = send_req(
            7,
            "textDocument/definition",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 25, "character": 12 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(
            def_hdr["uri"].as_str().unwrap(),
            crate::path_to_uri(&linkage_canon).unwrap().as_str()
        );
        assert_eq!(def_hdr["range"]["start"]["line"], 3);

        // 8. Go-to-Definition on `#include <asm/linkage.h>` -> `linkage.h` line 0!
        let def_inc = send_req(
            8,
            "textDocument/definition",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 0, "character": 14 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(
            def_inc["uri"].as_str().unwrap(),
            crate::path_to_uri(&linkage_canon).unwrap().as_str()
        );
        assert_eq!(def_inc["range"]["start"]["line"], 0);

        // 9. Go-to-Definition on `PUSH` passed as argument inside `MAP(REGS_LO, PUSH)` (line 24, col 18)
        let def_push = send_req(
            9,
            "textDocument/definition",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 24, "character": 18 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(def_push["uri"].as_str().unwrap(), uri.as_str());
        assert_eq!(def_push["range"]["start"]["line"], 18);

        // 10. Go-to-Definition on macro-defined label `call my_trap_entry` (line 26, col 12)
        //     jumps straight to `my_trap_entry` inside `SYM_FUNC_START(my_trap_entry)` (line 22)!
        let def_lbl = send_req(
            10,
            "textDocument/definition",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 26, "character": 12 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(def_lbl["uri"].as_str().unwrap(), uri.as_str());
        assert_eq!(def_lbl["range"]["start"]["line"], 22);
        assert_eq!(def_lbl["range"]["start"]["character"], 15);

        // 11. Signature Help inside `MAP(REGS_LO, PUSH)` (line 24, col 17 -> second arg `f`!)
        let sig_macro = send_req(
            11,
            "textDocument/signatureHelp",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 24, "character": 17 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(sig_macro["signatures"][0]["label"], "MAP(c, f)");
        assert_eq!(sig_macro["activeParameter"], 1);

        // 12. Signature Help on macro-expanded instruction `STORE SAVED_REG, OFFSET_CAUSE(sp)` (line 23, col 12)
        let sig_store = send_req(
            12,
            "textDocument/signatureHelp",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 23, "character": 12 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert_eq!(sig_store["signatures"][0]["label"], "STORE (sw)");
        assert!(
            sig_store["signatures"][0]["documentation"]["value"]
                .as_str()
                .unwrap()
                .contains("sw ")
        );

        // 13. Rename current-file macro `XLEN` -> updates `#define XLEN`, `PUSH`, and `OFFSET_CAUSE`!
        let rename_xlen = send_req(
            13,
            "textDocument/rename",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 10, "character": 9 },
                "newName": "WORD_BYTES"
            }),
            &mut doc_store,
            &mut store,
        );
        let xlen_lines: Vec<u64> = rename_xlen["changes"][uri.as_str()]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["range"]["start"]["line"].as_u64().unwrap())
            .collect();
        assert_eq!(xlen_lines, vec![10, 18, 20]);

        // 14. Semantic Tokens include MACRO (type 1) and FUNCTION (type 0) for active code,
        //     and emit NO semantic tokens over inactive `#else` lines 12..=14 (so TextMate syntax
        //     highlighting stays intact and dimming is applied via `asm-lsp/inactiveRegions`).
        let sem = send_req(
            14,
            "textDocument/semanticTokens/full",
            serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
            &mut doc_store,
            &mut store,
        );
        let raw_data: Vec<u32> = sem["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        let mut sem_entries = Vec::new();
        let (mut cur_line, mut cur_start) = (0u32, 0u32);
        for chunk in raw_data.as_chunks::<5>().0 {
            cur_line += chunk[0];
            cur_start = if chunk[0] == 0 {
                cur_start + chunk[1]
            } else {
                chunk[1]
            };
            sem_entries.push((cur_line, cur_start, chunk[3], chunk[4]));
        }
        // `my_trap_entry` on line 22 col 15 -> FUNCTION (0) + DECLARATION (1)
        assert!(sem_entries.contains(&(22, 15, 0, 1)), "{sem_entries:?}");
        // `SYM_FUNC_START` on line 22 col 0 -> MACRO (1)
        assert!(sem_entries.contains(&(22, 0, 1, 0)), "{sem_entries:?}");
        // Inactive `#else` lines 12..=14 must NOT receive overriding COMMENT semantic tokens
        assert!(
            sem_entries.iter().all(|&(line, ..)| !(12..=14).contains(&line)),
            "Inactive lines should keep syntax highlighting without semantic override: {sem_entries:?}"
        );

        // 14b. `asm-lsp/inactiveRegions` notification reports exact dimmed ranges on didOpen & clears on didClose
        let nested_uri = Uri::from_str(&format!(
            "file://{}",
            src_dir.join("inactive_nested.S").display()
        ))
        .unwrap();
        let nested_src = "\
#if 0
    mov r0, #1
#ifdef INNER
    mov r1, #2
#endif
    mov r2, #3
#endif
    nop
";
        crate::handle::handle_notification(
            lsp_server::Notification {
                method: "textDocument/didOpen".to_string(),
                params: serde_json::json!({
                    "textDocument": {
                        "uri": nested_uri.as_str(),
                        "languageId": "asm",
                        "version": 0,
                        "text": nested_src
                    }
                }),
            },
            &server_conn,
            &mut doc_store,
            &root_config,
            &mut store,
        )
        .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Notification(notif) => {
                assert_eq!(notif.method, "asm-lsp/inactiveRegions");
                assert_eq!(notif.params["textDocument"]["uri"], nested_uri.as_str());
                let regions = notif.params["regions"].as_array().unwrap();
                assert_eq!(regions.len(), 1, "Expected one contiguous range: {regions:?}");
                assert_eq!(regions[0]["start"]["line"], 1);
                assert_eq!(regions[0]["start"]["character"], 0);
                assert_eq!(regions[0]["end"]["line"], 5);
                assert_eq!(regions[0]["end"]["character"], "    mov r2, #3".len());
            }
            other => panic!("Expected asm-lsp/inactiveRegions notification, got {other:?}"),
        }
        crate::handle::handle_notification(
            lsp_server::Notification {
                method: "textDocument/didClose".to_string(),
                params: serde_json::json!({
                    "textDocument": { "uri": nested_uri.as_str() }
                }),
            },
            &server_conn,
            &mut doc_store,
            &root_config,
            &mut store,
        )
        .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Notification(notif) => {
                assert_eq!(notif.method, "asm-lsp/inactiveRegions");
                assert_eq!(notif.params["regions"], serde_json::json!([]));
            }
            other => panic!("Expected empty asm-lsp/inactiveRegions on close, got {other:?}"),
        }
        // Drain empty publishDiagnostics if pull diagnostics is false
        if !store.client_supports_pull_diagnostics {
            let _ = client_conn.receiver.recv().unwrap();
        }

        // 15. Completion: `#include "<cursor>"`, `#def<cursor>`, macro snippets & macro operands
        let comp_uri = Uri::from_str(&format!(
            "file://{}",
            src_dir.join("comp_test.S").display()
        ))
        .unwrap();
        let comp_src = "\
#include <asm/>
#def
#define MY_FUNC(a, b) ((a) + (b))
#define MY_CONST 123
    MY_
    addi a0, x0, MY_
";
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: comp_uri.clone(),
                    language_id: "asm".to_string(),
                    version: 0,
                    text: comp_src.to_string(),
                },
            },
            &mut doc_store,
        );
        // `#include <asm/<cursor>>` -> suggests `linkage.h`
        let comp_inc = send_req(
            15,
            "textDocument/completion",
            serde_json::json!({
                "textDocument": { "uri": comp_uri.as_str() },
                "position": { "line": 0, "character": 14 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert!(
            comp_inc["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["label"] == "linkage.h"),
            "Expected linkage.h in #include completion: {comp_inc}"
        );
        // `#def<cursor>` -> suggests `define`
        let comp_dir = send_req(
            16,
            "textDocument/completion",
            serde_json::json!({
                "textDocument": { "uri": comp_uri.as_str() },
                "position": { "line": 1, "character": 4 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert!(
            comp_dir["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["label"] == "define")
        );
        // `MY_<cursor>` -> suggests `MY_FUNC` with snippet `MY_FUNC(${1:a}, ${2:b})` and `MY_CONST`
        let comp_mac = send_req(
            17,
            "textDocument/completion",
            serde_json::json!({
                "textDocument": { "uri": comp_uri.as_str() },
                "position": { "line": 5, "character": 20 }
            }),
            &mut doc_store,
            &mut store,
        );
        let mac_items = comp_mac["items"].as_array().unwrap();
        let my_func = mac_items
            .iter()
            .find(|i| i["label"] == "MY_FUNC")
            .expect("Expected MY_FUNC completion");
        let expected_snippet = concat!("MY_FUNC($", "{1:a}, $", "{2:b})");
        assert_eq!(my_func["textEdit"]["newText"], expected_snippet);
        assert_eq!(my_func["labelDetails"]["detail"], "(a, b)");
        assert!(mac_items.iter().any(|i| i["label"] == "MY_CONST"));
        // `__*` builtins must NOT pollute non-underscore completion
        assert!(!mac_items.iter().any(|i| i["label"].as_str().unwrap().starts_with("__")));

        // 16. Caching & performance verification: identical `Arc` pointer returned on cache hit,
        //     and automatic invalidation when an included header is modified on disk!
        let cached_1 =
            crate::get_or_analyze_document(&uri, &root_config, &mut doc_store, &mut store).unwrap();
        let cached_2 =
            crate::get_or_analyze_document(&uri, &root_config, &mut doc_store, &mut store).unwrap();
        assert!(std::sync::Arc::ptr_eq(&cached_1, &cached_2));

        // Modify `local_regs.h` (changing file length guarantees stamp changes even within 1ms)
        std::fs::write(&local_h, "#define SAVED_REG t1 // updated\n").unwrap();
        let cached_3 =
            crate::get_or_analyze_document(&uri, &root_config, &mut doc_store, &mut store).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&cached_2, &cached_3));
        let hover_saved = send_req(
            18,
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 23, "character": 12 }
            }),
            &mut doc_store,
            &mut store,
        );
        assert!(
            hover_saved["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("t1"),
            "Expected cache invalidation after header edit, got: {hover_saved}"
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn diagnostics_attach_header_errors_and_macro_notes_as_related_info() {
        let tmp_root = std::env::temp_dir().join(format!(
            "asm_lsp_diag_macro_notes_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(&tmp_root).unwrap();

        let bad_hdr = tmp_root.join("bad_cfg.h");
        std::fs::write(&bad_hdr, "#define OK 1\n#error \"bad config header\"\n").unwrap();
        let main_s = tmp_root.join("test_hdr_err.S");
        let main_src = "#include \"bad_cfg.h\"\n.globl main\nmain:\n    nop\n";
        std::fs::write(&main_s, main_src).unwrap();

        let main_canon = main_s.canonicalize().unwrap();
        let hdr_canon = bad_hdr.canonicalize().unwrap();
        let uri = Uri::from_str(&format!("file://{}", main_canon.display())).unwrap();

        let mut cfg = x86_x86_64_test_config();
        cfg.opts = Some(ConfigOptions::default());
        let diags = crate::handle::collect_diagnostics(
            &uri,
            &cfg,
            crate::ConfigSource::Fallback,
            &Vec::new(),
            Some(main_src),
        );
        // Should report the header `#error` on line 0 (`#include "bad_cfg.h"`) with
        // `related_information` pointing to `bad_cfg.h` line 1!
        assert!(!diags.is_empty(), "Expected diagnostic for #error in header");
        assert_eq!(diags[0].range.start.line, 0);
        assert_eq!(diags[0].severity, Some(lsp_types::DiagnosticSeverity::ERROR));
        assert!(
            diags[0].message.contains("bad_cfg.h")
                && diags[0].message.contains("bad config header"),
            "Unexpected header diag message: {}",
            diags[0].message
        );
        let rel = diags[0]
            .related_information
            .as_ref()
            .expect("Expected related_information pointing to bad_cfg.h");
        assert_eq!(
            rel[0].location.uri.as_str(),
            crate::path_to_uri(&hdr_canon).unwrap().as_str()
        );
        assert_eq!(rel[0].location.range.start.line, 1);

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn macro_preprocessing_and_cached_analysis_performance() {
        use std::fmt::Write as _;

        // Generate a realistic 600-line macro-heavy RISC-V assembly file with higher-order macros
        let mut src = String::from(
            "#define concat_temp(x, y) x ## y\n\
             #define concat(x, y) concat_temp(x, y)\n\
             #define MAP(c, f) c(f)\n\
             #define XLEN 4\n\
             #define STORE sw\n\
             #define LOAD lw\n\
             #define REGS_4(f) f(1) f(3) f(4) f(5)\n\
             #define PUSH(n) STORE concat(x, n), (n * XLEN)(sp);\n\
             #define POP(n)  LOAD  concat(x, n), (n * XLEN)(sp);\n\
             #define SYM_START(name) .globl name; name:\n",
        );
        for i in 0..100 {
            writeln!(
                &mut src,
                "SYM_START(handler_{i})\n\
                     addi sp, sp, -(8 * XLEN)\n\
                     MAP(REGS_4, PUSH)\n\
                     STORE t0, (4 * XLEN)(sp)\n\
                     MAP(REGS_4, POP)\n\
                     ret"
            )
            .unwrap();
        }

        let uri = Uri::from_str("file:///perf_bench.S").unwrap();
        let root_config = crate::RootConfig::default();
        let mut store = ServerStore::default();
        Arch::RISCV.setup_instructions(&mut store.names_to_info.instructions);
        Arch::RISCV.setup_registers(&mut store.names_to_info.registers);

        let mut doc_store = DocumentStore::new();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "riscv".to_string(),
                    version: 0,
                    text: src,
                },
            },
            &mut doc_store,
        );

        let t0 = std::time::Instant::now();
        let first = crate::get_or_analyze_document(&uri, &root_config, &mut doc_store, &mut store)
            .expect("Expected initial analysis");
        let cold_ms = t0.elapsed().as_millis();
        assert_eq!(first.labels.defs.len(), 100);
        // Even in unoptimized debug builds, 600 lines with 200 higher-order MAP expansions
        // must complete well under 500ms (typically ~5-20ms in debug, <2ms in release).
        assert!(
            cold_ms < 500,
            "Cold preprocessing took too long: {cold_ms}ms"
        );

        let t1 = std::time::Instant::now();
        for _ in 0..1000 {
            let hit =
                crate::get_or_analyze_document(&uri, &root_config, &mut doc_store, &mut store)
                    .expect("Expected cache hit");
            assert!(std::sync::Arc::ptr_eq(&first, &hit));
        }
        let warm_us = t1.elapsed().as_micros();
        assert!(
            warm_us < 100_000,
            "1000 cached lookups took too long: {warm_us}us"
        );
    }

    #[test]
    fn unlisted_asm_file_transfers_same_language_compile_command_for_macros_and_diagnostics() {
        let tmp_root = std::env::temp_dir().join(format!(
            "asm_lsp_zephyr_fallback_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);

        let inc_dir = tmp_root.join("include");
        let core_dir = tmp_root.join("arch").join("core");
        std::fs::create_dir_all(&inc_dir).unwrap();
        std::fs::create_dir_all(&core_dir).unwrap();

        std::fs::write(
            inc_dir.join("toolchain.h"),
            "#if defined(_ASMLANGUAGE)\n\
             #define MY_PROLOGUE .text\n\
             #define GTEXT(sym) .globl sym\n\
             #endif\n",
        )
        .unwrap();

        let listed_s = core_dir.join("reset.S");
        let listed_c = core_dir.join("timing.c");
        let unlisted_s = core_dir.join("irq_relay.S");
        let asm_src = "#include <toolchain.h>\nMY_PROLOGUE\nGTEXT(my_fn)\nmy_fn:\n    nop\n";
        std::fs::write(&listed_s, asm_src).unwrap();
        std::fs::write(&listed_c, "int x;\n").unwrap();
        std::fs::write(&unlisted_s, asm_src).unwrap();

        let root_canon = tmp_root.canonicalize().unwrap();
        let inc_canon = inc_dir.canonicalize().unwrap();
        let listed_s_canon = listed_s.canonicalize().unwrap();
        let listed_c_canon = listed_c.canonicalize().unwrap();
        let unlisted_s_canon = unlisted_s.canonicalize().unwrap();

        // Mirrors Zephyr: `.c` entry appears AFTER `.S` entry in the same directory and lacks `-D_ASMLANGUAGE`.
        let cc_json = serde_json::json!([
            {
                "directory": root_canon.display().to_string(),
                "file": listed_s_canon.display().to_string(),
                "command": format!(
                    "gcc -I{} -D_ASMLANGUAGE -fdiagnostics-color=always -xassembler-with-cpp -c {} -o reset.o",
                    inc_canon.display(),
                    listed_s_canon.display()
                )
            },
            {
                "directory": root_canon.display().to_string(),
                "file": listed_c_canon.display().to_string(),
                "command": format!(
                    "gcc -I{} -std=c11 -c {} -o timing.o",
                    inc_canon.display(),
                    listed_c_canon.display()
                )
            }
        ]);
        std::fs::write(
            root_canon.join("compile_commands.json"),
            serde_json::to_string_pretty(&cc_json).unwrap(),
        )
        .unwrap();

        let uri = Uri::from_str(&format!("file://{}", unlisted_s_canon.display())).unwrap();
        let root_config = crate::RootConfig::default();
        let mut store = ServerStore {
            client_supports_pull_diagnostics: true,
            ..Default::default()
        };
        let mut doc_store = DocumentStore::new();
        crate::handle::handle_did_open_text_document_notification(
            &DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "asm".to_string(),
                    version: 0,
                    text: asm_src.to_string(),
                },
            },
            &mut doc_store,
        );

        let (server_conn, client_conn) = lsp_server::Connection::memory();

        // 1. Hover on `MY_PROLOGUE` must resolve (proving `.S` entry with `-D_ASMLANGUAGE` was chosen over `timing.c`)
        let hover_req = lsp_server::Request {
            id: lsp_server::RequestId::from(1),
            method: "textDocument/hover".to_string(),
            params: serde_json::json!({
                "textDocument": { "uri": uri.as_str() },
                "position": { "line": 1, "character": 3 }
            }),
        };
        crate::handle::handle_request(
            hover_req,
            &server_conn,
            &root_config,
            &mut doc_store,
            &mut store,
        )
        .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                let md = resp.result.unwrap()["contents"]["value"]
                    .as_str()
                    .unwrap()
                    .to_string();
                assert!(md.contains("### macro `MY_PROLOGUE`"), "got:\n{md}");
                assert!(md.contains(".text"), "got:\n{md}");
            }
            other => panic!("Expected hover response, got {other:?}"),
        }

        // 2. Pull diagnostics must transfer the `.S` compile command -> 0 errors (no `No such file or directory`!)
        let diag_req = lsp_server::Request {
            id: lsp_server::RequestId::from(2),
            method: "textDocument/diagnostic".to_string(),
            params: serde_json::json!({ "textDocument": { "uri": uri.as_str() } }),
        };
        crate::handle::handle_request(
            diag_req,
            &server_conn,
            &root_config,
            &mut doc_store,
            &mut store,
        )
        .unwrap();
        match client_conn.receiver.recv().unwrap() {
            lsp_server::Message::Response(resp) => {
                let items = resp.result.unwrap()["items"].as_array().unwrap().clone();
                assert!(
                    items.is_empty(),
                    "Expected 0 diagnostics for unlisted .S using transferred compile command, got: {items:?}"
                );
            }
            other => panic!("Expected diagnostic response, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
