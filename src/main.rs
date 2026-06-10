#![no_main]
#![no_std]

use core::panic::PanicInfo;
use defmt::{error, info};
use defmt_rtt as _;
use embassy_stm32::gpio::{Input, Level, Output, Pull, Speed};
use embassy_stm32::pac::timer::vals;
use embassy_stm32::peripherals::TIM5;
use embassy_stm32::rcc::{Hse, HseMode, Pll, PllDiv, PllMul, PllPreDiv, PllSource, Sysclk};
use embassy_stm32::time::Hertz;
use embassy_stm32::timer::low_level::Timer;

// ---------- MCP3561R constants ----------

const DEV_ADDR: u8 = 0x01 << 6;

const REG_ADCDATA: u8 = 0x00 << 2;
const REG_CONFIG0: u8 = 0x01 << 2;
const REG_CONFIG2: u8 = 0x03 << 2;
const REG_CONFIG3: u8 = 0x04 << 2;
const REG_MUX: u8 = 0x06 << 2;

const INC_WRITE: u8 = 0b10;
const STATIC_READ: u8 = 0b01;

const CMD_WRITE_CONFIG0: u8 = DEV_ADDR | REG_CONFIG0 | INC_WRITE; // 0x46
const CMD_WRITE_CONFIG2: u8 = DEV_ADDR | REG_CONFIG2 | INC_WRITE; // 0x4E
const CMD_WRITE_CONFIG3: u8 = DEV_ADDR | REG_CONFIG3 | INC_WRITE; // 0x52
const CMD_WRITE_MUX: u8 = DEV_ADDR | REG_MUX | INC_WRITE; // 0x5A
const CMD_READ_ADCDATA: u8 = DEV_ADDR | REG_ADCDATA | STATIC_READ; // 0x41

const FAST_CONV_START: u8 = DEV_ADDR | (0b1010 << 2); // 0x68
const FAST_RESET: u8 = DEV_ADDR | (0b1110 << 2); // 0x78

const CONFIG0_VAL: u8 = 0x40; // external vref
const CONFIG2_VAL: u8 = 0xCB; // boost ×2
const CONFIG3_CONTINUOUS: u8 = 0xC0; // continuous mode
const MUX_AGND_AGND: u8 = 0x88;
const MUX_CH0_CH1: u8 = 0x01;

#[cortex_m_rt::entry]
fn main() -> ! {
    // -------------------- General --------------------
    let mut config = embassy_stm32::Config::default();
    config.rcc.hse = Some(Hse {
        freq: Hertz(16_000_000),
        mode: HseMode::Oscillator,
    });

    config.rcc.pll1 = Some(Pll {
        source: PllSource::HSE,
        prediv: PllPreDiv::DIV2,   // HSE / 2 = 8MHz
        mul: PllMul::MUL60,        // 8MHz * 60 = 480MHz
        divr: Some(PllDiv::DIV3),  // 480MHz / 3 = 160MHz (sys_ck)
        divq: Some(PllDiv::DIV10), // 480MHz / 10 = 48MHz (USB)
        divp: Some(PllDiv::DIV15), // 480MHz / 15 = 32MHz (USBOTG)
    });
    config.rcc.sys = Sysclk::PLL1_R;

    let p = embassy_stm32::init(config);

    let pin_adc_clk = p.PC10;
    let pin_adc_miso = p.PC12;
    let pin_adc_mosi = p.PC11;
    let pin_adc1_cs = p.PC0;
    let pin_adc_mclk = p.PB1;

    // -------------------- Microsecond Timer --------------------
    let tim = Timer::new(p.TIM5);
    let psc = embassy_stm32::rcc::frequency::<TIM5>().0 / 1_000_000 - 1;
    tim.regs_gp32().psc().write_value(psc as u16);
    tim.regs_gp32()
        .cr1()
        .modify(|r| r.set_urs(vals::Urs::COUNTER_ONLY));
    tim.regs_gp32().egr().write(|r| r.set_ug(true));
    tim.regs_gp32()
        .cr1()
        .modify(|r| r.set_urs(vals::Urs::ANY_EVENT));
    tim.start();
    core::mem::forget(tim);

    // -------------------- SPI --------------------
    let mut spi = Spi {
        sck: Output::new(pin_adc_clk, Level::Low, Speed::VeryHigh),
        miso: Input::new(pin_adc_miso, Pull::None),
        mosi: Output::new(pin_adc_mosi, Level::Low, Speed::VeryHigh),
        cs: Output::new(pin_adc1_cs, Level::High, Speed::VeryHigh),
        mclk: Output::new(pin_adc_mclk, Level::Low, Speed::VeryHigh),
        injected_mclk_pulses: 0,
    };

    // -------------------- Main --------------------
    // Setup ADC
    spi.fast_cmd(FAST_RESET);
    delay_us(100);
    spi.write_reg(CMD_WRITE_CONFIG0, CONFIG0_VAL);
    spi.write_reg(CMD_WRITE_CONFIG2, CONFIG2_VAL);
    spi.write_reg(CMD_WRITE_CONFIG3, CONFIG3_CONTINUOUS);
    spi.fast_cmd(FAST_CONV_START);

    // magic number where glitches happen frequently
    const NUM_MCLK_PULSES: u32 = 47;

    let mut good_ones = 0u32;
    loop {
        // set to offset measurement with MCLK pulses interleaved
        spi.injected_mclk_pulses = NUM_MCLK_PULSES;
        spi.write_reg(CMD_WRITE_MUX, MUX_AGND_AGND);
        spi.injected_mclk_pulses = 0;

        // convert and check for glitch
        spi.mclk_pulses(5000);
        let val = spi.read_adc();
        if val >= 0 {
            spi.mclk_pulses(5000);
            let val2 = spi.read_adc();
            spi.mclk_pulses(5000);
            let val3 = spi.read_adc();
            info!("GLITCH val={} val2={} val3={} after {} good ones", val, val2, val3, good_ones);
            good_ones = 0;
        } else {
            good_ones += 1
        }

        // set to normal measurement
        spi.write_reg(CMD_WRITE_MUX, MUX_CH0_CH1)
    }
}

/// Bit-bang SPI (mode 0: CPOL=0, CPHA=0, MSB first)
struct Spi {
    sck: Output<'static>,
    mosi: Output<'static>,
    miso: Input<'static>,
    cs: Output<'static>,
    mclk: Output<'static>,
    injected_mclk_pulses: u32,
}

impl Spi {
    fn mclk_pulses(&mut self, n: u32) {
        for _ in 0..n {
            self.mclk.set_high();
            delay_us(5);
            self.mclk.set_low();
            delay_us(5);
        }
    }

    /// Send a byte and return the received byte.
    fn byte(&mut self, tx: u8) -> u8 {
        let mut rx = 0u8;
        let mut shift = tx;
        for _ in 0..8 {
            if shift & 0x80 != 0 {
                self.mosi.set_high();
            } else {
                self.mosi.set_low();
            }
            shift <<= 1;
            self.sck.set_high();
            delay_us(10);
            rx = (rx << 1) | self.miso.is_high() as u8;
            self.sck.set_low();
            delay_us(10);
        }
        rx
    }

    fn fast_cmd(&mut self, cmd: u8) {
        self.cs.set_low();
        delay_us(10);
        self.byte(cmd);
        self.cs.set_high();
        delay_us(10);
    }

    fn write_reg(&mut self, cmd: u8, val: u8) {
        self.cs.set_low();
        delay_us(10);
        self.byte(cmd);
        self.mclk_pulses(self.injected_mclk_pulses);
        self.byte(val);
        self.cs.set_high();
        delay_us(10);
    }

    fn read_adc(&mut self) -> i32 {
        self.cs.set_low();
        delay_us(10);
        let status = self.byte(CMD_READ_ADCDATA);
        assert_eq!(status, 0x13);

        let b1 = self.byte(0x00);
        let b2 = self.byte(0x00);
        let b3 = self.byte(0x00);
        self.cs.set_high();
        delay_us(10);
        let mut val = (b1 as i32) << 16 | (b2 as i32) << 8 | b3 as i32;
        if val & 0x0080_0000 != 0 {
            val |= 0xFF00_0000u32 as i32;
        }
        val
    }
}

fn get_time_us() -> u32 {
    embassy_stm32::pac::TIM5.cnt().read()
}

fn delay_us(us: u32) {
    let now = get_time_us();
    while get_time_us().wrapping_sub(now) < us {}
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    error!("{}", defmt::Display2Format(info));
    loop {}
}
