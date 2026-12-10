use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Instant};

const RESULTS_HTML: &str = include_str!("../results.html");
const SAMPLE_RATE: f64 = 1_000_000.0_f64;
const FREQUENCY: f64 = 2000.0_f64;
const TOTAL_TIME: f64 = 0.005_f64; // seconds
const NUM_SAMPLES: usize = (SAMPLE_RATE * TOTAL_TIME) as usize;
const TIME_SCALE_MS: f64 = NUM_SAMPLES as f64 / SAMPLE_RATE * 1000.0;
const WELD_ACTIVE_START: f64 = 0.0005; // seconds
const WELD_ACTIVE_END: f64 = 0.0045; // seconds
const PEAK_CURRENT: f64 = 1000.0; // Amps
const DUTY_CYCLE: f64 = 0.4;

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
        let voltage = self.mutual_inductance * di_dt;
        self.prev_current = current;
        voltage
    }
}

pub struct RogowskiDcEstimator {
    alpha: f64,
    dt_over_m: f64,
    integrator: f64,
    period_buf: Vec<f64>,
    avg_buf: Vec<f64>,
    idx: usize,
    avg_sum: f64,
}

impl RogowskiDcEstimator {
    /// Creates a new estimator from physical parameters.
    /// `max_droop`: fractional droop allowed per PWM period (e.g., 0.01 for 1%).
    pub fn new(sample_rate_hz: f64, pwm_freq_hz: f64, mutual_inductance_h: f64, max_droop: f64) -> Self {
        let samples_per_period = (sample_rate_hz / pwm_freq_hz).round() as usize;
        let t_pwm = 1.0 / pwm_freq_hz;
        let tau = t_pwm / max_droop;
        let alpha = (-1.0 / (sample_rate_hz * tau)).exp();

        Self {
            alpha,
            dt_over_m: (1.0 / sample_rate_hz) / mutual_inductance_h,
            integrator: 0.0,
            period_buf: vec![0.0; samples_per_period],
            avg_buf: vec![0.0; samples_per_period],
            idx: 0,
            avg_sum: 0.0,
        }
    }

    /// Processes one Rogowski coil voltage sample and returns the estimated DC average current.
    pub fn update(&mut self, v_coil: f64) -> f64 {
        // 1. Bipolar leaky integration
        self.integrator = self.alpha * self.integrator + v_coil * self.dt_over_m;

        // 2. Baseline restoration (shift 1-period rolling minimum back to 0 A)
        self.period_buf[self.idx] = self.integrator;
        let baseline = self.period_buf.iter().copied().fold(f64::INFINITY, f64::min);
        let i_restored = self.integrator - baseline;

        // 3. O(1) rolling moving average over one PWM period
        self.avg_sum -= self.avg_buf[self.idx];
        self.avg_buf[self.idx] = i_restored;
        self.avg_sum += i_restored;

        self.idx = (self.idx + 1) % self.period_buf.len();

        self.avg_sum / (self.avg_buf.len() as f64)
    }
}

fn generate_weld_current(t: f64, peak_amps: f64) -> f64 {
    let period = 1.0 / FREQUENCY;      // 500 µs
    let pulse_width = period * DUTY_CYCLE;
    let edge_time = 2.0e-6;            // 2 µs switching transition
    let phase_time = (t - WELD_ACTIVE_START) % period;

    if t < WELD_ACTIVE_START || t > WELD_ACTIVE_END {
        return 0.0; // No current outside the active weld window
    }
    else if phase_time <= edge_time {
        peak_amps * (phase_time / edge_time)
    } else if phase_time > edge_time  && phase_time < (pulse_width - edge_time) {
        peak_amps
    } else if phase_time < pulse_width {
        peak_amps * ((pulse_width - phase_time) / edge_time)
    } else {
        0.0
    }
}

fn main() {
    let mut coil = RogowskiCoil::new(20.0, 50.0, SAMPLE_RATE);
    let mut estimator = RogowskiDcEstimator::new(SAMPLE_RATE, FREQUENCY, 63.662e-9, 0.01);
    let mut samples: Vec<f64> = Vec::with_capacity(NUM_SAMPLES);
    let mut currents: Vec<f64> = Vec::with_capacity(NUM_SAMPLES);
    for i in 0..NUM_SAMPLES {
        let t = i as f64 / SAMPLE_RATE;
        let current = generate_weld_current(t, PEAK_CURRENT);
        samples.push(coil.update(current));
        currents.push(current);
    }

    let mut integrated: Vec<f64> = Vec::with_capacity(samples.len());
    let start = Instant::now();
    for val in &samples {
        integrated.push(estimator.update(*val));
    }
    let end = Instant::now();
    let duration = end.duration_since(start);
    println!("Integration took: {:?} microseconds", duration.as_micros());
    println!("Time per sample: {:?} microseconds", duration.as_micros() as f64 / samples.len() as f64);
    let high_count = currents[250..500].iter().filter(|&&i| i == PEAK_CURRENT).count();
    println!("High samples per period: {high_count} / 250");


    let listener = TcpListener::bind("127.0.0.1:7878").unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        handle_connection(&mut stream, &currents, &samples, &integrated);
    }
}

fn handle_connection(mut stream: &std::net::TcpStream, currents: &Vec<f64>, data: &Vec<f64>, integrated: &Vec<f64>) {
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
            .zip(currents.iter())
            .map(|((v, r), c)| (v, r, c))
            .map(|(v, r, c)| {
                let current_index = index;
                index += 1;
                format!(
                    r#"{{"t":"{}","v":{},"r":{},"c":{}}}"#,
                    current_index,
                    v,
                    r,
                    c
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