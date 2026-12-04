use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Instant};

const RESULTS_HTML: &str = include_str!("../results.html");
const SAMPLE_RATE: f64 = 40_000.0_f64;
const FREQUENCY: f64 = 2000.0_f64;
const TOTAL_TIME: f64 = 0.5_f64; // seconds
const NUM_SAMPLES: usize = (SAMPLE_RATE * TOTAL_TIME) as usize;
const TIME_SCALE_MS: f64 = NUM_SAMPLES as f64 / SAMPLE_RATE * 1000.0;
const WELD_ACTIVE_START: f64 = 0.05; // seconds
const WELD_ACTIVE_END: f64 = 0.45; // seconds

struct RogowskiCoil {
    mutual_inductance: f64,
    prev_current: f64,
    dt: f64,
}

impl RogowskiCoil {
    fn new(sensitivity_mv_per_ka: f64, rated_frequency: f64, sampling_frequency: f64) -> Self {
        Self {
            mutual_inductance: (sensitivity_mv_per_ka * 1e-6) / (2.0 * std::f64::consts::PI * rated_frequency),
            prev_current: 0.0,
            dt: 1.0 / sampling_frequency,
        }
    }

    // This results a voltage output that is proportional to the rate of change of current (di/dt) through the Rogowski coil.
    fn update(&mut self, current: f64) -> f64 {
        let di_dt = (current - self.prev_current) / self.dt;
        let voltage = -self.mutual_inductance * di_dt;
        self.prev_current = current;
        voltage
    }
}

struct UnipolarIntegrator {
    v_out: f64,
    dt: f64,
    r_in: f64,
    r_f: f64,
    c_f: f64,
    v_rail: f64,
}

impl UnipolarIntegrator {
    fn new(sample_rate: f64, r_in: f64, r_f: f64, c_f: f64, v_supply: f64) -> Self {
        Self {
            v_out: 0.0,
            dt: 1.0 / sample_rate,
            r_in,
            r_f,
            c_f,
            v_rail: v_supply - 0.1, // Slightly below supply voltage to avoid saturation
        }
    }

    fn update(&mut self, v_in: f64) -> f64 {
        // Negative coil spikes pump current into Cf (+dv/dt); positive spikes are
        // clamped near 0V by the single-supply op-amp's ground rail / input protection
        let i_in = if v_in < 0.0 { v_in / self.r_in } else { 0.0 };
        let i_f = self.v_out / self.r_f;
        let i_c = i_in + i_f;
        let dv_dt = -i_c / self.c_f;
        self.v_out += dv_dt * self.dt;

        // Clamp the output voltage to the rail voltage
        // Unipolar output cannot go below 0V GND
        self.v_out = self.v_out.clamp(0.0, self.v_rail);

        self.v_out
    }
}

// Generates a 2 kHz, 5% duty cycle weld current pulse train with finite rise/fall time
fn generate_weld_current(t: f64, weld_active: bool, peak_amps: f64) -> f64 {
    if !weld_active {
        return 0.0;
    }
    let period = 1.0 / FREQUENCY;      // 500 µs
    let pulse_width = period * 0.05;   // 25 µs (5% duty cycle)
    let edge_time = 2.0e-6;            // 2 µs switching transition
    let phase_time = t % period;

    if phase_time < edge_time {
        peak_amps * (phase_time / edge_time)
    } else if phase_time < pulse_width {
        peak_amps
    } else if phase_time < pulse_width + edge_time {
        peak_amps * (1.0 - (phase_time - pulse_width) / edge_time)
    } else {
        0.0
    }
}

fn main() {
    let mut coil = RogowskiCoil::new(20.0, 50.0, SAMPLE_RATE);
    let mut integrator = UnipolarIntegrator::new(SAMPLE_RATE, 15_000.0, 100_000.0, 100e-9, 5.0);
    let mut samples: Vec<f64> = Vec::with_capacity(NUM_SAMPLES);
    for i in 0..NUM_SAMPLES {
        let t = i as f64 / SAMPLE_RATE;
        let weld_active = (WELD_ACTIVE_START..=WELD_ACTIVE_END).contains(&t); // Weld active between 5 ms and 40 ms
        let current = generate_weld_current(t, weld_active, 1000.0); //
        samples.push(coil.update(current));
    }

    let mut integrated: Vec<f64> = Vec::with_capacity(samples.len());
    let start = Instant::now();
    for val in &samples {
        integrated.push(integrator.update(*val));
    }
    let end = Instant::now();
    let duration = end.duration_since(start);
    println!("Integration took: {:?} microseconds", duration.as_micros());
    println!("Time per sample: {:?} microseconds", duration.as_micros() as f64 / samples.len() as f64);

    let listener = TcpListener::bind("127.0.0.1:7878").unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        handle_connection(&mut stream, &samples, &integrated);
    }
}

fn handle_connection(mut stream: &std::net::TcpStream, data: &Vec<f64>, integrated: &Vec<f64>) {
    let buf_reader = BufReader::new(stream);
    let http_request: String = buf_reader
        .lines()
        .next()
        .unwrap()
        .unwrap();

    let mut index = 0;

    if http_request == "GET / HTTP/1.1" {
        let status_line = "HTTP/1.1 200 OK";
        let contents = RESULTS_HTML.replace("ARGS_HERE", &format!("Sample Rate: {} Hz, Frequency: {} Hz, Samples: {} ({} ms)", SAMPLE_RATE, FREQUENCY, NUM_SAMPLES, TIME_SCALE_MS));
        let length = contents.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{contents}");
        stream.write_all(response.as_bytes()).unwrap();
    } else if http_request == "GET /data HTTP/1.1" {
        let status_line = "HTTP/1.1 200 OK";
        let items: Vec<String> = data
            .iter()
            .zip(integrated.iter())
            .map(|(v, r)| {
                let current_index = index;
                index += 1;
                format!(
                    r#"{{"t":"{}","v":{},"r":{}}}"#,
                    current_index,
                    v,
                    r
                )
            })
            .collect();
        let json_string = format!("[{}]", items.join(","));
        let length = json_string.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{json_string}");
        stream.write_all(response.as_bytes()).unwrap();
    } else {
        let status_line = "HTTP/1.1 404 NOT FOUND";
        let contents = fs::read_to_string("404.html").unwrap();
        let length = contents.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{contents}");
        stream.write_all(response.as_bytes()).unwrap();
    }
    
}