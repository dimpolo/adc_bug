MEMORY
{
    FLASH : ORIGIN = 0x08000000, LENGTH = 512K /* keep most flash reserved */
    RAM   : ORIGIN = 0x20000000, LENGTH = 3008K /* SRAM + SRAM2 + SRAM3 + SRAM5 + SRAM6 */
}