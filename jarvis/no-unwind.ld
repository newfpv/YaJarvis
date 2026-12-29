/* Таблицы раскрутки стека не нужны: паника сразу завершает программу (panic = "abort"), а место ошибки
   она печатает сама. С LTO флаг -Cforce-unwind-tables=no их не убирает, поэтому выбрасываем при компоновке. */
SECTIONS {
  /DISCARD/ : { *(.eh_frame) *(.eh_frame.*) *(.gcc_except_table) *(.gcc_except_table.*) }
} INSERT AFTER .rodata;
